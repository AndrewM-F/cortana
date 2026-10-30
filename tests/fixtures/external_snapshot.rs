use std::{env, fs, io, io::Write};

fn main() -> io::Result<()> {
    let input = env::args_os().nth(1).expect("snapshot path is required");
    io::stdout().write_all(&fs::read(input)?)
}
