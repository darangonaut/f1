//! f1gen library: Jolpica sync, Telegram notifications and static site generation.

pub mod config;
pub mod db;
pub mod jolpica;
pub mod render;
pub mod site;
pub mod sync;
pub mod teams;
pub mod telegram;
pub mod util;

/// FNV-1a, a stable hash for change signatures.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Hash of all embedded templates — a change forces a full rebuild.
pub fn templates_hash() -> u64 {
    fnv1a(render::TEMPLATE_SOURCES.concat().as_bytes())
}
