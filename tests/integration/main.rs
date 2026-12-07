// SPDX-License-Identifier: Apache-2.0
//! Consolidated integration suite for `susi-tools` and `local-harvest`.

#[path = "../../src/git_program.rs"]
mod git_program;

mod copies;
mod docs_commands;
mod githook;
mod harvest;
mod read_only;
mod speed;
mod write;
