// SPDX-License-Identifier: GPL-3.0-or-later

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

/// Prints `a1:<hex>  path` for each file, so that two devices can be compared.
/// Files without a hash go to stderr and make it exit with 1.
fn main() -> ExitCode {
    let files: Vec<OsString> = std::env::args_os().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: ishell-audiohash <file>...");
        return ExitCode::from(2);
    }
    let mut status = ExitCode::SUCCESS;
    for file in files {
        let path = Path::new(&file).display();
        match ishell_audiohash::audio_hash_path(&file) {
            Ok(hash) => {
                // Whoever was reading is gone: there is no one to tell.
                if writeln!(io::stdout(), "{hash}  {path}").is_err() {
                    return ExitCode::FAILURE;
                }
            }
            Err(error) => {
                eprintln!("ishell-audiohash: {path}: {error}");
                status = ExitCode::FAILURE;
            }
        }
    }
    status
}
