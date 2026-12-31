// Cargo matches transitive chrono 0.4 requirements by package name and version.
// Re-export the same maintained implementation used by direct consumers.
#![no_std]
pub use sad_chrono::*;
