//! `rebon-verve`: a script as a process of its own, on Verve.
//!
//! What rebon starts where it used to start Node: a contained plugin host,
//! a Code Mode program, an agent or a server that is an npm package — each a
//! separate process the OS sandbox may wrap, under Verve's permission model
//! (`--permission --allow-fs-read=…`). It is `verve run`, with the native
//! Cordis defined as the in-process host defines it, so a contained
//! composition resolves `cordis` the same way (see `verve::cli`); started as
//! `node` or `npx`, or as `rebon-verve x`, it is Node's and `npx`'s command
//! line (see `rebon_verve_host::runner`).

fn main() -> std::process::ExitCode {
    rebon_verve_host::runner::main(std::env::args_os())
}
