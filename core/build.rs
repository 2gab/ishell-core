// SPDX-License-Identifier: GPL-3.0-or-later

use std::process::Command;

fn main() {
    let git_sha = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|sha| sha.trim().to_string())
        .filter(|sha| !sha.is_empty());

    if let Some(sha) = git_sha {
        println!("cargo:rustc-env=ISHELL_CORE_GIT_SHA={sha}");
    }
}
