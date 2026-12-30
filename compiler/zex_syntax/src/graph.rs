//! The packages in a build and their dependencies (spec §38.3). Produced by
//! `zex_pkg`, consumed by the loader.

use std::path::PathBuf;

use crate::manifest::Manifest;

/// The first package is the one being built. Without a graph, the program is just
/// that package or a single file.
#[derive(Clone, Debug, Default)]
pub struct PackageGraph {
    pub packages: Vec<PackageNode>,
}

/// A package in the build, identified by its name and major version. There's
/// exactly one per such pair.
#[derive(Clone, Debug)]
pub struct PackageNode {
    /// Contains `zex.toml` and `src/`. The path has no symlinks in it.
    pub dir: PathBuf,
    /// Its `features` are the ones enabled for this build, unified over all dependents.
    pub manifest: Manifest,
    pub is_root: bool,
    /// Fetched from a repository. Its files show up in messages as
    /// `markdown-1.4.0/...`, no matter where the cache is.
    pub fetched: bool,
    /// What its files can import, apart from `std` and its own modules.
    pub deps: Vec<Edge>,
}

#[derive(Clone, Debug)]
pub struct Edge {
    /// First component of the import path
    pub name: String,
    /// Index into `packages`
    pub to: usize,
    /// Dev dependency: tests only
    pub dev: bool,
}
