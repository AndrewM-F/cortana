use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    time::Duration,
};

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let value = |name: &str| args[args.iter().position(|arg| arg == name).unwrap() + 1].clone();
    let data = PathBuf::from(value("--data-dir"));
    let digest = value("--expected-catalog-digest");
    let quantization = value("--quantization");
    let model = args.last().unwrap();
    assert_eq!(args[args.len() - 2], "--");
    fs::create_dir_all(&data).unwrap();
    let action = if args.iter().any(|arg| arg == "download") {
        assert!(args.iter().any(|arg| arg == "--release-catalog"));
        "download"
    } else {
        assert!(args.iter().any(|arg| arg == "--cached-catalog"));
        "verify"
    };
    writeln!(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(data.join("trace"))
            .unwrap(),
        "{action}"
    )
    .unwrap();
    if quantization == "slow" && action == "download" {
        fs::write(data.join("pid"), std::process::id().to_string()).unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }
    let model = if quantization == "wrong-receipt" && action == "download" {
        "Synthetic/Other"
    } else {
        model
    };
    let revision = "c".repeat(40);
    if action == "download" {
        println!(
            "{{\"catalog_digest\":\"{digest}\",\"model_id\":\"{model}\",\"source_revision\":\"{revision}\",\"quantization\":\"{quantization}\",\"platform\":{{\"os\":\"{}\",\"architecture\":\"{}\"}},\"size_bytes\":123,\"requires_license_acceptance\":false,\"license_accepted\":false,\"license_accepted_at_unix_ms\":null,\"installed\":true}}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
    } else {
        let integrity = if quantization == "bad-integrity" {
            "not_verified"
        } else {
            "verified"
        };
        println!(
            "{{\"integrity\":\"{integrity}\",\"catalog_digest\":\"{digest}\",\"model_id\":\"{model}\",\"source_revision\":\"{revision}\",\"quantization\":\"{quantization}\",\"file_count\":1}}"
        );
    }
}
