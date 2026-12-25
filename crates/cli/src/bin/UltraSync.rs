#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

fn main() -> anyhow::Result<()> {
    usync_cli::main(true)
}
