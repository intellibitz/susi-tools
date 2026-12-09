// SPDX-License-Identifier: Apache-2.0
//! `susi-tools` CLI entry point.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    susi_tools::cli::main()
}
