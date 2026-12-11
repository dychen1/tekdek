//! Relay extension.
//!
//! This module runs tekdek as a Relay extension (Relay Extension Contract v1).
//! Relay starts `tekdek relay-ext serve` as a worker and sends it the page's
//! route requests. Relay runs `tekdek relay-ext cli` for `relay tekdek ...`.
//! The bundle in `relay-extension/` holds the manifest and the page files.
//!
//! The worker only reads: the `.tekdek` stores of a session's folders and the
//! attachments under the extension data folder. Only the CLI writes, and only
//! under the data folder.
//!
//! # Sections
//!
//! `Limits` holds the names, the limits, and the schema versions.
//! `Entry` routes `serve`, `cli`, and `install`.
//! `Ids` makes digests and opaque ids.

mod artifacts;
mod changes;
mod cli;
mod model;
mod patch;
mod read;
mod schema;
mod serve;
mod views;

#[cfg(test)]
mod tests;

use std::{
    collections::hash_map::RandomState,
    fmt::Write as _,
    hash::{BuildHasher, Hasher},
    io::{BufRead, Write},
    path::PathBuf,
};

use sha2::{Digest, Sha256};

// -----------------------------------------------------------------------------
// Limits
// -----------------------------------------------------------------------------

/// The extension name: `relay tekdek`, and the folder of its data.
const NAME: &str = "tekdek";
/// The data folder that Relay gives the extension.
const DATA_DIR_VAR: &str = "RELAY_EXT_DATA_DIR";
/// The Relay binary that Relay gives the extension CLI.
const RELAY_BIN_VAR: &str = "RELAY_BIN";

const MAX_DIFF_BYTES: u64 = 4 * 1024 * 1024; // A frozen diff holds two flows and every step's lines; real ones stay well under 1 MiB.
const MAX_FLOW_BYTES: u64 = 4 * 1024 * 1024; // One frozen flow generation: tens of steps, far smaller than a diff.
const MAX_GRAPH_BYTES: u64 = 16 * 1024 * 1024; // tekdek's own repo indexes to 2.45 MiB, so 16 MiB fits large repos.
const MAX_POINTER_BYTES: u64 = 4 * 1024; // A flow's current.json holds one digest and one ordinal.
const MAX_ATTACH_RECORD_BYTES: u64 = 256 * 1024; // One session's attachment record: metadata only, the artifacts live in blobs.
const MAX_GIT_META_BYTES: u64 = 64 * 1024; // .git, HEAD, and one ref file; packed-refs is read up to this size only.
const MAX_CHANGE_LINES: usize = 800; // Lines of one edit sent to the page: a full screen many times over, bounded JSON per edit.
const MAX_EDIT_CACHE: usize = 50_000; // Parsed edit counts kept between polls (about 100 bytes each); lines are parsed again on demand.
const MAX_EDITS_PER_PAGE: usize = 25; // Edits of one file per /change page; a hot file gets more with the cursor.
const MAX_ARTIFACT_CACHE: usize = 32; // Parsed artifacts kept between polls: a few sessions' stores, not every graph ever read.
const MAX_ARTIFACTS_PER_STORE: usize = 200; // Diffs or flows listed from one store; more are truncated, not scanned.
const MAX_NAME_CHARS: usize = 200; // An artifact name is a short label, not a document.
const MAX_REQUEST_BYTES: u64 = 64 * 1024 * 1024; // One request line: a session's edit metadata, or a page of payloads.
const CHANGES_API_VERSION: u64 = 1; // Version of the /changes, /change, and /system bodies.
const ATTACH_SCHEMA_VERSION: u64 = 1; // Version of the attachment records.
const FILE_MODE_PRIVATE: u32 = 0o600; // Owner-only permissions for attachment records and blobs.
const DIR_MODE_PRIVATE: u32 = 0o700; // Owner-only permissions for the data folder.
const OPAQUE_ID_LENGTH: usize = 12; // Base64url characters of a file row or artifact id: 72 bits, keyed per process.
const SESSION_KEY_LENGTH: usize = 12; // Base64url characters of a Relay session key.
const REVISION_LENGTH: usize = 16; // Hex characters of a change set's revision: enough to tell two polls apart.
const SALT_BYTES: usize = 16; // A 128-bit per-process salt: ids are useless outside this process.

// -----------------------------------------------------------------------------
// Entry
// -----------------------------------------------------------------------------

/// The usage of `tekdek relay-ext`.
pub const USAGE: &str = "usage: tekdek relay-ext <command>
  serve      Answer Relay's route requests on standard input and output.
  cli <attach|freeze|index|list> ...
             Run `relay tekdek ...`. Relay sets RELAY_EXT_DATA_DIR and RELAY_BIN.
  install [--relay <relay-bin>]
             Install this tekdek binary as a Relay extension.
See docs/relay-extension.md.";

/// Runs one `tekdek relay-ext` command line and returns its exit code.
///
/// `serve` reads `input` and writes `output` until `input` ends. The other
/// commands print to standard output and standard error.
pub fn run(arguments: &[String], input: &mut impl BufRead, output: &mut impl Write) -> u8 {
    let result = match arguments.split_first() {
        // Answer route requests until Relay closes the pipe.
        Some((command, [])) if command == "serve" => {
            serve::serve(&data_dir(), input, output).map_err(|error| error.to_string())
        }
        // Run one `relay tekdek` command.
        Some((command, rest)) if command == "cli" => cli::run(rest),
        // Install the bundle into Relay.
        Some((command, rest)) if command == "install" => cli::install(rest),
        // Refuse anything else with the usage.
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("error: {message}");
            2
        }
    }
}

/// The extension data folder: `RELAY_EXT_DATA_DIR`, or `~/.relay/ext-data/tekdek`.
fn data_dir() -> PathBuf {
    std::env::var_os(DATA_DIR_VAR)
        .filter(|value| !value.is_empty())
        .map_or_else(
            || {
                dirs::home_dir()
                    .unwrap_or_default()
                    .join(".relay")
                    .join("ext-data")
                    .join(NAME)
            },
            PathBuf::from,
        )
}

// -----------------------------------------------------------------------------
// Ids
// -----------------------------------------------------------------------------

fn sha256_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Whether `text` is a base64url id of exactly `length` characters.
fn is_opaque(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A random salt for this process. `RandomState` keys come from the system's random source.
fn random_salt() -> [u8; SALT_BYTES] {
    let mut salt = [0u8; SALT_BYTES];
    for chunk in salt.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(0);
        chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
    }
    salt
}

/// HMAC-SHA256(salt, text) as base64url, cut to `length` characters: an id stable for this process only.
fn keyed_digest(salt: &[u8; SALT_BYTES], text: &str, length: usize) -> String {
    const BLOCK: usize = 64; // The SHA-256 block size, as HMAC pads the key to it.
    let mut block = [0u8; BLOCK];
    block[..SALT_BYTES].copy_from_slice(salt);
    let pad = |byte: u8| block.iter().map(|b| b ^ byte).collect::<Vec<u8>>();
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(text.as_bytes())
        .finalize();
    let digest = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    let mut key = base64url(&digest);
    key.truncate(length);
    key
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (at, byte)| {
            word | u32::from(*byte) << (16 - 8 * at)
        });
        for at in 0..=chunk.len() {
            text.push(char::from(ALPHABET[(word >> (18 - 6 * at)) as usize & 63]));
        }
    }
    text
}
