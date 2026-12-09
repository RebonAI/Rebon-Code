//! What `npx` is asked to run: `name`, `name@1.2.3`, `name@^1`, `name@next`,
//! `@scope/name@1.2.3`.

use crate::range::{Range, Version};
use crate::Error;

/// Which versions of the package are wanted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// One version, spelled out: needs no registry once it is on disk.
    Exact(String),
    /// A range (`^1.2`, `>=1 <3`, `1.x`): the registry says which version.
    Range(String),
    /// A dist-tag, `latest` when none was written.
    Tag(String),
}

/// A package from the npm registry, and which of its versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSpec {
    pub name: String,
    pub request: Request,
}

impl PackageSpec {
    pub fn parse(text: &str) -> Result<PackageSpec, Error> {
        let text = text.trim();
        let refuse = |reason: &str| Error::Spec {
            spec: text.to_string(),
            reason: reason.to_string(),
        };
        if text.is_empty() {
            return Err(refuse("there is no package name"));
        }
        // Only the registry's packages: a path, a git URL or a tarball URL is
        // not something `npx` fetches by name, and the installer takes none
        // of them.
        if text.starts_with(['.', '/', '\\', '~'])
            || text.contains("://")
            || text.contains(':')
            || text.starts_with("github.com/")
        {
            return Err(refuse(
                "only packages from the npm registry can be run (a name, with a version, range or tag if wanted)",
            ));
        }
        // The version starts at the first `@` that is not the scope's.
        let split = text
            .char_indices()
            .skip(1)
            .find(|(_, c)| *c == '@')
            .map(|(index, _)| index);
        let (name, wanted) = match split {
            Some(index) => (&text[..index], Some(&text[index + 1..])),
            None => (text, None),
        };
        valid_name(name).map_err(|reason| refuse(&reason))?;
        let request = match wanted {
            None | Some("") => Request::Tag("latest".into()),
            Some(wanted) if Version::parse(wanted).is_some() => Request::Exact(wanted.to_string()),
            Some(wanted) if Range::parse(wanted).is_some() => Request::Range(wanted.to_string()),
            // A tag starts with a letter: what starts with a digit was meant
            // as a version, and is not one.
            Some(wanted)
                if wanted.starts_with(|c: char| c.is_ascii_alphabetic())
                    && wanted
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) =>
            {
                Request::Tag(wanted.to_string())
            }
            Some(wanted) => {
                return Err(refuse(&format!(
                    "`{wanted}` is not a version, a range or a tag"
                )))
            }
        };
        Ok(PackageSpec {
            name: name.to_string(),
            request,
        })
    }

    /// The name without its scope: what a package's one command is called.
    pub fn unscoped_name(&self) -> &str {
        unscoped(&self.name)
    }

    /// The spec as the installer is asked for it.
    pub fn installer_spec(&self) -> String {
        match &self.request {
            Request::Exact(wanted) | Request::Range(wanted) | Request::Tag(wanted) => {
                format!("{}@{wanted}", self.name)
            }
        }
    }
}

pub(crate) fn unscoped(name: &str) -> &str {
    name.rsplit_once('/').map_or(name, |(_, name)| name)
}

/// npm's rule for a name, loosened to what old packages still use: `name` or
/// `@scope/name`, each of letters, digits and `-._~`, never starting with `.`
/// or `_`. The name becomes a directory name here, so nothing else gets in.
fn valid_name(name: &str) -> Result<(), String> {
    let part = |part: &str| -> Result<(), String> {
        if part.is_empty()
            || part.starts_with(['.', '_'])
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
        {
            Err(format!("`{name}` is not a package name"))
        } else {
            Ok(())
        }
    };
    if name.len() > 214 {
        return Err("the package name is too long".into());
    }
    match name.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, name)) => part(scope).and_then(|()| part(name)),
            None => Err(format!("`{name}` is not a package name")),
        },
        None => part(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> (String, Request) {
        let spec = PackageSpec::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        (spec.name, spec.request)
    }

    #[test]
    fn a_bare_name_wants_the_latest_tag() {
        assert_eq!(
            parsed("cowsay"),
            ("cowsay".into(), Request::Tag("latest".into()))
        );
        assert_eq!(
            parsed("cowsay@"),
            ("cowsay".into(), Request::Tag("latest".into()))
        );
        assert_eq!(
            parsed("  cowsay "),
            ("cowsay".into(), Request::Tag("latest".into()))
        );
    }

    #[test]
    fn an_exact_version_is_told_from_a_range_and_a_tag() {
        assert_eq!(parsed("pi-acp@0.0.35").1, Request::Exact("0.0.35".into()));
        assert_eq!(
            parsed("a@1.2.3-beta.1").1,
            Request::Exact("1.2.3-beta.1".into())
        );
        assert_eq!(parsed("a@^1.2").1, Request::Range("^1.2".into()));
        assert_eq!(parsed("a@~1.2.3").1, Request::Range("~1.2.3".into()));
        assert_eq!(parsed("a@1.x").1, Request::Range("1.x".into()));
        assert_eq!(parsed("a@>=1 <3").1, Request::Range(">=1 <3".into()));
        assert_eq!(parsed("a@*").1, Request::Range("*".into()));
        assert_eq!(parsed("a@1").1, Request::Range("1".into()));
        assert_eq!(parsed("a@v1.2.3").1, Request::Range("v1.2.3".into()));
        assert_eq!(parsed("a@next").1, Request::Tag("next".into()));
        assert_eq!(parsed("a@latest").1, Request::Tag("latest".into()));
        assert_eq!(parsed("a@beta-2").1, Request::Tag("beta-2".into()));
    }

    #[test]
    fn a_scope_is_part_of_the_name_not_the_version() {
        assert_eq!(
            parsed("@modelcontextprotocol/server-everything"),
            (
                "@modelcontextprotocol/server-everything".into(),
                Request::Tag("latest".into())
            )
        );
        assert_eq!(
            parsed("@scope/pkg@1.0.0"),
            ("@scope/pkg".into(), Request::Exact("1.0.0".into()))
        );
        assert_eq!(parsed("@scope/pkg@^2").1, Request::Range("^2".into()));
        let spec = PackageSpec::parse("@scope/pkg@1.0.0").unwrap();
        assert_eq!(spec.unscoped_name(), "pkg");
        assert_eq!(spec.installer_spec(), "@scope/pkg@1.0.0");
        assert_eq!(
            PackageSpec::parse("plain").unwrap().unscoped_name(),
            "plain"
        );
    }

    #[test]
    fn what_is_not_a_registry_package_is_refused_with_the_spec_named() {
        for text in [
            "",
            "   ",
            "@",
            "@scope",
            "@scope/",
            "@/name",
            "./local",
            "../up",
            "/abs/path",
            "C:\\x",
            "git+https://github.com/a/b",
            "github:a/b",
            "https://example.com/p.tgz",
            "file:../p",
            "a/b",
            "a b",
            "_hidden",
            ".dot",
            "a@^",
            "a@1.2.3.4.5",
            "a@one two",
            "a@!",
        ] {
            let error = PackageSpec::parse(text).expect_err(text);
            assert!(matches!(error, Error::Spec { .. }), "{text}: {error}");
        }
        let message = PackageSpec::parse("a@!").unwrap_err().to_string();
        assert!(message.contains("a@!"), "{message}");
    }

    #[test]
    fn a_name_cannot_reach_out_of_the_cache_directory() {
        for text in ["..", "../x", "a/../b", "@a/../b", "a\\b", "@a/b/c"] {
            assert!(PackageSpec::parse(text).is_err(), "{text}");
        }
    }
}
