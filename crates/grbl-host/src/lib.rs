// SPDX-License-Identifier: GPL-3.0-or-later
//! `cuthulhu-grbld`: a cutter that answers as a networked GRBL laser, so LightBurn can send to
//! it. LightBurn's G-code is read into passes and cut through `cutplan::plan_cut`, the same
//! chokepoint every other caller uses; see `docs/lightburn.md`.

pub mod config;
pub mod dryrun;
pub mod gcode;
pub mod grbl;
pub mod job;
pub mod server;
