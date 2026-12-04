//! Safe wrappers over the few Win32 calls AtticDB needs, and the vector scan's AVX2 kernel.
//!
//! This is the only workspace crate that may use `unsafe`. Every other crate forbids it.
//! On targets other than Windows only the dot product is here.

// Win32 calls are foreign functions, and the AVX2 kernel needs a CPU check, so they need
// unsafe. Each block states why it is sound.
#![allow(unsafe_code)]
#![deny(missing_docs)]
#![warn(clippy::undocumented_unsafe_blocks)]

mod dot;
pub use dot::{dot_i8, dot_i8_kernel, dot_i8_rows};

#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use win::{
    allocated_bytes, disinherit_all, disinherit_stdio, fill_random, free_space,
    rename_write_through, try_lock_past_eof, unlock_past_eof,
};
