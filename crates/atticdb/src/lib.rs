//! The AtticDB server, its HTTP client half, the MCP adapter and the studio bridge.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod api;
pub mod auth;
pub mod cli;
pub mod client;
pub mod config;
pub mod connect;
pub mod doctor;
pub mod export;
#[cfg(feature = "fault-inject")]
pub mod fault;
mod handoff;
pub mod home;
pub mod hook;
pub mod hosted;
pub mod http;
pub mod jsonedit;
pub mod launch;
pub mod listen;
pub mod mcp;
pub mod ops;
pub mod outcome;
pub mod pause;
mod platform;
pub mod purge;
mod redact;
pub mod scope;
mod seed;
#[cfg(feature = "semantic")]
pub mod semantic;
pub mod serve;
pub mod setup;
pub mod studio;
pub mod tree;
mod update;
pub mod upgrade;

#[cfg(unix)]
use std::io::Read;

/// The version this binary reports. Release builds set `ATTICDB_RELEASE_VERSION` from the git
/// tag at compile time. Main is protected, so no bot commits a bump to Cargo.toml. Any other
/// build reports the Cargo.toml version plus `+dev`.
pub const VERSION: &str = match option_env!("ATTICDB_RELEASE_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => concat!(env!("CARGO_PKG_VERSION"), "+dev"),
};

/// Spawns `command`, retrying up to 10 times, 20 ms apart, while Linux says the program is
/// busy (ETXTBSY). That happens while the file is open for writing, for example while it is
/// being updated, or in tests that just wrote a fake program while another thread forked.
pub(crate) fn spawn(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    for _ in 1..10 {
        match command.spawn() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            spawned => return spawned,
        }
    }
    command.spawn()
}

/// Returns `bytes` random bytes as lowercase hex.
/// Unix reads `/dev/urandom`. Windows calls `BCryptGenRandom`.
pub fn random_hex(bytes: usize) -> std::io::Result<String> {
    let mut buf = vec![0; bytes];
    fill_random(&mut buf)?;
    Ok(buf.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Fills `buf` from the OS random source.
/// Other targets get an error, never a predictable token.
fn fill_random(buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open("/dev/urandom")?.read_exact(buf)
    }
    #[cfg(windows)]
    {
        atticdb_sys::fill_random(buf)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buf;
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no random source on this target"))
    }
}
