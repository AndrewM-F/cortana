use std::{
    env, fs,
    io::{self, Write},
    thread,
    time::Duration,
};

fn main() {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("fixture mode");
    if mode == "sleep" {
        thread::sleep(Duration::from_secs(30));
        return;
    }
    if mode == "fail" {
        std::process::exit(1);
    }
    let path = args.next().expect("fixture path");
    let remaining: Vec<_> = args.collect();
    let cap = remaining
        .windows(2)
        .any(|pair| pair[0] == "--max-documents" && pair[1] == "1");
    let any_cap = remaining.iter().any(|arg| arg == "--max-documents");
    if ((mode == "cap-one" || mode == "require-cap") && !cap) || (mode == "no-cap" && any_cap) {
        std::process::exit(1);
    }
    let bytes = fs::read(path).expect("read fixture");
    let output = if mode == "cap-one" {
        &bytes[..bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |i| i + 1)]
    } else {
        &bytes
    };
    io::stdout().write_all(output).expect("write fixture");
}
