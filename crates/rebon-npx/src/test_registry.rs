//! An npm registry served from the test's own process, so a test that installs
//! a package never reaches npmjs.org and never depends on what is published
//! there today. It answers what Verve's installer asks — a package's
//! document, and its tarball — and counts what it was asked.
//!
//! Compiled for this crate's tests and, with the `test-support` feature, for
//! the tests of the crates that install through `rebon-npx`.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha512};

use crate::range::Version;

struct Published {
    manifest: Value,
    tarball: Vec<u8>,
    integrity: String,
}

#[derive(Default)]
struct Shared {
    /// name → version → what was published.
    packages: Mutex<BTreeMap<String, BTreeMap<String, Published>>>,
    /// name → tag → version.
    tags: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    requests: Mutex<Vec<String>>,
}

pub struct TestRegistry {
    address: SocketAddr,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TestRegistry {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free local port");
        listener
            .set_nonblocking(true)
            .expect("a non-blocking listener");
        let address = listener.local_addr().expect("the bound address");
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::spawn(move || serve(listener, shared, stop))
        };
        Self {
            address,
            shared,
            stop,
            thread: Some(thread),
        }
    }

    /// The registry's URL, with its trailing slash.
    pub fn url(&self) -> String {
        format!("http://{}/", self.address)
    }

    /// The environment a child process runs `rebon-verve x` in to reach this
    /// registry and nothing else: its cache under `config_dir`, and no proxy
    /// the machine happens to have between it and 127.0.0.1.
    pub fn env_for(&self, config_dir: &std::path::Path) -> Vec<(String, String)> {
        let mut env = vec![
            (
                "REBON_CONFIG_DIR".to_string(),
                config_dir.to_string_lossy().into_owned(),
            ),
            ("NPM_CONFIG_REGISTRY".to_string(), self.url()),
        ];
        for proxy in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            env.push((proxy.to_string(), String::new()));
        }
        env
    }

    /// Publishes `name@version`. `fields` joins its `package.json`
    /// (`bin`, `dependencies`, …); `files` are what the tarball holds besides.
    /// `latest` follows the highest version published unless a tag was set.
    pub fn publish(&self, name: &str, version: &str, fields: Value, files: &[(&str, &str)]) {
        let mut manifest = Map::new();
        manifest.insert("name".into(), name.into());
        manifest.insert("version".into(), version.into());
        if let Value::Object(fields) = fields {
            manifest.extend(fields);
        }
        let manifest = Value::Object(manifest);
        let mut entries = vec![("package.json".to_string(), manifest.to_string())];
        entries.extend(
            files
                .iter()
                .map(|(path, text)| (path.to_string(), text.to_string())),
        );
        let tarball = tarball_of(&entries);
        let integrity = format!(
            "sha512-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&tarball))
        );
        self.shared
            .packages
            .lock()
            .expect("registry packages poisoned")
            .entry(name.to_string())
            .or_default()
            .insert(
                version.to_string(),
                Published {
                    manifest,
                    tarball,
                    integrity,
                },
            );
    }

    /// Points a dist-tag at a version.
    pub fn tag(&self, name: &str, tag: &str, version: &str) {
        self.shared
            .tags
            .lock()
            .expect("registry tags poisoned")
            .entry(name.to_string())
            .or_default()
            .insert(tag.to_string(), version.to_string());
    }

    /// Every path asked for so far, in order.
    pub fn requests(&self) -> Vec<String> {
        self.shared
            .requests
            .lock()
            .expect("registry requests poisoned")
            .clone()
    }

    /// How many tarballs were fetched.
    pub fn tarball_requests(&self) -> usize {
        self.requests()
            .iter()
            .filter(|path| path.ends_with(".tgz"))
            .count()
    }

    /// How many package documents were fetched.
    pub fn document_requests(&self) -> usize {
        self.requests()
            .iter()
            .filter(|path| !path.ends_with(".tgz"))
            .count()
    }

    pub fn forget_requests(&self) {
        self.shared
            .requests
            .lock()
            .expect("registry requests poisoned")
            .clear();
    }

    /// Takes the registry away: what asks for it next finds nothing listening,
    /// as with no network.
    pub fn go_offline(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the registry thread");
        }
    }
}

impl Drop for TestRegistry {
    fn drop(&mut self) {
        self.go_offline();
    }
}

fn tarball_of(entries: &[(String, String)]) -> Vec<u8> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for (path, text) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, format!("package/{path}"), text.as_bytes())
            .expect("an entry in memory");
    }
    builder
        .into_inner()
        .expect("the archive in memory")
        .finish()
        .expect("the compressed archive in memory")
}

fn serve(listener: TcpListener, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let (shared, url) = (
                    shared.clone(),
                    format!(
                        "http://{}/",
                        listener.local_addr().expect("the bound address")
                    ),
                );
                std::thread::spawn(move || answer(stream, &shared, &url));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("the test registry stopped accepting: {error}"),
        }
    }
}

fn answer(mut stream: TcpStream, shared: &Shared, url: &str) {
    stream.set_nonblocking(false).expect("a blocking stream");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a read timeout");
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
    }
    let text = String::from_utf8_lossy(&request);
    let path = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    shared
        .requests
        .lock()
        .expect("registry requests poisoned")
        .push(path.clone());
    let (status, content_type, body) = route(shared, url, &path);
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // The client may have gone; there is nobody to tell.
    if stream.write_all(head.as_bytes()).is_ok() {
        stream.write_all(&body).ok();
    }
}

fn route(shared: &Shared, url: &str, path: &str) -> (&'static str, &'static str, Vec<u8>) {
    let not_found = || {
        (
            "404 Not Found",
            "application/json",
            br#"{"error":"not found"}"#.to_vec(),
        )
    };
    let packages = shared.packages.lock().expect("registry packages poisoned");
    if let Some(file) = path.strip_prefix("/-/") {
        let found = packages.iter().find_map(|(name, versions)| {
            let unscoped = name.rsplit('/').next().unwrap_or(name);
            versions.iter().find_map(|(version, published)| {
                (file == format!("{unscoped}-{version}.tgz")).then(|| published.tarball.clone())
            })
        });
        return match found {
            Some(bytes) => ("200 OK", "application/octet-stream", bytes),
            None => not_found(),
        };
    }
    let name = path
        .trim_start_matches('/')
        .replace("%2f", "/")
        .replace("%2F", "/");
    let Some(versions) = packages.get(&name) else {
        return not_found();
    };
    let tags = shared.tags.lock().expect("registry tags poisoned");
    let mut dist_tags: BTreeMap<String, String> = tags.get(&name).cloned().unwrap_or_default();
    if !dist_tags.contains_key("latest") {
        let highest = versions
            .keys()
            .filter_map(|version| Version::parse(version).map(|parsed| (parsed, version)))
            .max();
        if let Some((_, highest)) = highest {
            dist_tags.insert("latest".into(), highest.clone());
        }
    }
    let unscoped = name.rsplit('/').next().unwrap_or(&name);
    let versions: Map<String, Value> = versions
        .iter()
        .map(|(version, published)| {
            let mut manifest = published.manifest.clone();
            manifest["dist"] = json!({
                "tarball": format!("{url}-/{unscoped}-{version}.tgz"),
                "integrity": published.integrity,
            });
            (version.clone(), manifest)
        })
        .collect();
    let document = json!({ "name": name, "dist-tags": dist_tags, "versions": versions });
    (
        "200 OK",
        "application/json",
        document.to_string().into_bytes(),
    )
}

/// Points `REBON_VERVE` at the `rebon-verve` the test's target directory
/// built, once, for tests of what runs on Verve. A test that cannot find it
/// fails rather than skips: build it with
/// `cargo build -p rebon-verve-host --bin rebon-verve`.
pub fn use_the_built_runner() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The runner, started unrestricted, makes `node` and `npx` shims in
        // the config home; a test has no business leaving them in the
        // developer's.
        std::env::set_var("REBON_VERVE_SHIMS", "off");
        if std::env::var_os(rebon_types::sibling_binary::VERVE_RUNNER_ENV).is_some() {
            return;
        }
        let executable = std::env::current_exe().expect("the test knows its own path");
        let runner = executable
            .parent()
            .and_then(std::path::Path::parent)
            .expect("a test binary lives in target/<profile>/deps")
            .join(rebon_types::sibling_binary::file_name(
                rebon_types::sibling_binary::VERVE_RUNNER,
            ));
        assert!(
            runner.is_file(),
            "this test needs the runner: `cargo build -p rebon-verve-host --bin rebon-verve`"
        );
        std::env::set_var(rebon_types::sibling_binary::VERVE_RUNNER_ENV, runner);
    });
}
