//! Isolated, Linux-only pilot capsule. No ordinary session, UI, config, provider
//! discovery, saved grants, shell registry, or global cache initialization here.
#![deny(warnings, clippy::all)]
mod authority;
mod cli;
mod codec;
mod consent;
mod dto;
mod fs;
mod provider;
mod result_read;
mod runtime;
mod supervisor;
mod tools;

pub(crate) use cli::{run, WorkerArgs};
type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone, PartialEq, Eq)]
enum Error {
    Invalid(&'static str),
    Unknown(&'static str),
}
impl Error {
    fn code(&self) -> &'static str {
        match self {
            Self::Invalid(s) | Self::Unknown(s) => s,
        }
    }
}

#[cfg(test)]
mod tests;
