//! 箱の起動役。使い方は `launch` の説明にある。

use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    deck_box::launch::main(std::env::args_os().skip(1).collect())
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("deck-box: Linux だけで動く");
    ExitCode::FAILURE
}
