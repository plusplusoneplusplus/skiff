//! The decisions skiff makes, as plain functions proved with
//! [Verus](https://github.com/verus-lang/verus) for all inputs: which page finished loading,
//! which cookies go where, when a page needs approval, and how far a certificate field reaches.
//! `README.md` lists what is proved and what is assumed.

#![forbid(unsafe_code)]
// Verus knows the plain forms; clippy's shorter ones have no specification.
#![allow(
    clippy::len_zero,
    clippy::manual_range_contains,
    clippy::needless_range_loop,
    clippy::new_without_default
)]

pub mod cookies;
pub mod der;
pub mod history;

#[cfg(test)]
mod tests;
