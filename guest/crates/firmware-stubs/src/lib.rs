//! Lets guest libraries link against the firmware's shared libraries without having them.
//!
//! To link against a shared library, the linker needs its name, its symbols and their versions,
//! not its code. `symbols/` lists these for what the guest libraries use, one file per library,
//! named as the library names itself (its soname). The build script makes a library without code
//! of each and puts it on the linker's search path. In the head unit, the loader then finds the
//! firmware's own libraries under these names.
//!
//! A crate with a `#[link(name = "…")]` for one of them depends on this crate. A function
//! or data it begins to use is added to the list: one symbol per line with its version, if the
//! library has versions; until then the linker reports it as undefined. A symbol that several
//! libraries have is listed once, in the library the others get it from.
#![no_std]
