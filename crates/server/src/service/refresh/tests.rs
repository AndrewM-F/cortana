use std::cell::RefCell;

use super::windows::{Plan, Task, plan};
use super::*;

const DOMAIN: &str = "gui/501";

struct Computer {
    root: tempfile::TempDir,
    config: Config,
    commands: RefCell<Vec<String>>,
}

impl Computer {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("units")).unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        let config = Config {
            data_dir: "/home/synthetic user/data".into(),
            ..Config::default()
        };
        Self {
            root,
            config,
            commands: RefCell::default(),
        }
    }

    fn units(&self) -> PathBuf {
        self.root.path().join("units")
    }

    fn work(&self) -> String {
        self.root.path().join("work").display().to_string()
    }

    fn write(&self, file: &str, body: &str) {
        std::fs::write(self.units().join(file), body).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.units().join(file)).unwrap()
    }

    /// Everything 0.96 installs on Linux, sync and vault included.
    fn install_v0_96(&self) {
        for name in ["embedding", "server", "sync", "backup", "vault"] {
            self.write(systemd_service_unit(name), &self.v0_96_service(name));
            if is_scheduled(name) {
                self.write(systemd_timer_unit(name), &v0_96_timer(name));
            }
        }
    }

    /// The text of `systemd_service_unit_body` in 0.96.7.
    fn v0_96_service(&self, name: &str) -> String {
        let (description, after, command, vault) = match name {
            "embedding" => (
                "Cortana local embedding supervisor",
                "network-online.target",
                r#""embedding-service""#,
                "",
            ),
            "server" => (
                "Cortana second-brain API",
                "network-online.target cortana-embedding.service",
                r#""serve" "--no-web""#,
                "",
            ),
            "sync" => (
                "Cortana knowledge source synchronization",
                "cortana-embedding.service",
                r#""sync" "--require-validation""#,
                "",
            ),
            "backup" => (
                "Cortana verified backup",
                "network-online.target",
                r#""backup" "--keep" "14""#,
                "",
            ),
            _ => (
                "Cortana derived Obsidian vault export",
                "network-online.target",
                r#""export-vault" "/home/synthetic user/100%% notes" "--workspace" "one" "--workspace" "two""#,
                r#" "/home/synthetic user""#,
            ),
        };
        let (kind, restart, install) = if is_scheduled(name) {
            ("oneshot", "", "")
        } else {
            (
                "simple",
                "Restart=on-failure\nRestartSec=5\n",
                "\n[Install]\nWantedBy=default.target\n",
            )
        };
        let work = self.work();
        format!(
            r#"[Unit]
Description={description}
After={after}

[Service]
Type={kind}
ExecStart="/opt/cortana/cortana" "--config" "/home/synthetic user/.config/cortana/config.toml" {command}
WorkingDirectory={work}
{restart}UMask=0077
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths="/home/synthetic user/data" "/home/synthetic user/.cache/huggingface"{vault}
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
{install}"#
        )
    }

    fn snapshot(&self) -> std::collections::BTreeMap<String, String> {
        std::fs::read_dir(self.units())
            .unwrap()
            .map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let body = self.read(&name);
                (name, body)
            })
            .collect()
    }

    fn systemd(&self, target: &Target, answer: impl Fn(&str) -> Ran) -> Result<RefreshReport> {
        self.commands.borrow_mut().clear();
        refresh_systemd(&self.config, target, &self.units(), &|arguments| {
            let command = arguments.join(" ");
            let ran = answer(&command);
            self.commands.borrow_mut().push(command);
            Ok(ran)
        })
    }

    fn launchd(&self, target: &Target, launchd: &Launchd) -> Result<RefreshReport> {
        self.commands.borrow_mut().clear();
        refresh_launchd(&self.config, target, &self.units(), DOMAIN, &|arguments| {
            self.commands.borrow_mut().push(arguments.join(" "));
            Ok(launchd.run(arguments))
        })
    }

    fn commands(&self) -> Vec<String> {
        self.commands.borrow().clone()
    }
}

/// The text of `systemd_timer_unit_body` in 0.96.7.
fn v0_96_timer(name: &str) -> String {
    let (description, seconds) = match name {
        "sync" => ("Synchronize Cortana knowledge sources", 1_800),
        "vault" => ("Export Cortana derived Obsidian vault", 86_400),
        _ => ("Back up Cortana", 86_400),
    };
    format!(
        "[Unit]\nDescription={description}\n\n[Timer]\nOnBootSec=5m\nOnUnitActiveSec={seconds}s\nPersistent=true\nRandomizedDelaySec=30\nUnit=cortana-{name}.service\n\n[Install]\nWantedBy=timers.target\n"
    )
}

fn target() -> Target {
    Target {
        executable: "/opt/cortana/cortana".into(),
        config: "/home/synthetic user/.config/cortana/config.toml".into(),
        adopt_missing: false,
        appimage_program: None,
        sync_seconds: None,
        backup_seconds: None,
    }
}

fn ran(output: &str) -> Ran {
    Ran {
        succeeded: true,
        output: output.into(),
    }
}

fn refused(output: &str) -> Ran {
    Ran {
        succeeded: false,
        output: output.into(),
    }
}

/// A user manager on which no sync is running.
fn idle(command: &str) -> Ran {
    ran(if command.starts_with("show") {
        "ActiveState=inactive\n"
    } else {
        ""
    })
}

#[test]
fn units_from_0_96_are_replaced_and_only_running_units_restart() {
    let computer = Computer::new();
    computer.install_v0_96();
    let report = computer.systemd(&target(), idle).unwrap();
    assert_eq!(
        report.refreshed,
        ["embedding", "server", "sync", "backup", "vault"]
    );
    assert!(report.postponed.is_empty() && report.skipped.is_empty());
    // `try-restart` leaves a stopped unit stopped; nothing is enabled or started,
    // and no one-time job is touched.
    assert_eq!(
        computer.commands(),
        [
            "show --property=ActiveState cortana-sync.service",
            "daemon-reload",
            "try-restart cortana-embedding.service",
            "try-restart cortana.service",
            "try-restart cortana-sync.timer",
            "try-restart cortana-backup.timer",
            "try-restart cortana-vault.timer",
        ]
    );
    let server = computer.read("cortana.service");
    assert!(
        server.contains(r#" "/home/synthetic user/.config/cortana""#),
        "{server}"
    );
    assert!(server.contains(r#" "-/"#), "{server}");
    let vault = computer.read("cortana-vault.service");
    assert!(vault.contains(r#""--workspace" "one" "--workspace" "two""#));
    assert!(vault.contains(r#""/home/synthetic user/100%% notes""#));
    let timer = computer.read("cortana-sync.timer");
    assert!(timer.contains("OnActiveSec=5m\nOnUnitActiveSec=1800s\n"));

    // Nothing is left to do, so nothing runs.
    let after = computer.snapshot();
    let report = computer.systemd(&target(), idle).unwrap();
    assert_eq!(report, RefreshReport::default());
    assert!(computer.commands().is_empty());
    assert_eq!(computer.snapshot(), after);
}

fn restart_replaced(
    computer: &Computer,
    report: &mut RefreshReport,
    sync: &str,
    replaced: &[u32],
) -> Vec<String> {
    computer.commands.borrow_mut().clear();
    restart_replaced_programs(
        &computer.units(),
        report,
        &|arguments| {
            let command = arguments.join(" ");
            let output = match command.as_str() {
                "show --property=MainPID cortana.service" => "MainPID=12\n".into(),
                "show --property=MainPID cortana-embedding.service" => "MainPID=11\n".into(),
                "show --property=ActiveState cortana-sync.service" => {
                    format!("ActiveState={sync}\n")
                }
                _ => String::new(),
            };
            computer.commands.borrow_mut().push(command);
            Ok(ran(&output))
        },
        &|pid| replaced.contains(&pid),
    )
    .unwrap();
    let commands = computer.commands();
    commands
        .into_iter()
        .filter(|command| !command.starts_with("show"))
        .collect()
}

#[test]
fn a_running_service_whose_program_was_replaced_restarts() {
    let computer = Computer::new();
    let mut report = RefreshReport::default();
    // Not installed: nothing is asked.
    assert!(restart_replaced(&computer, &mut report, "inactive", &[11, 12]).is_empty());
    assert!(computer.commands().is_empty());

    computer.install_v0_96();
    assert!(restart_replaced(&computer, &mut report, "inactive", &[]).is_empty());
    assert_eq!(report, RefreshReport::default());

    // A running sync embeds through the other service, which has to wait.
    let ran = restart_replaced(&computer, &mut report, "activating", &[11, 12]);
    assert_eq!(ran, ["try-restart cortana.service"]);
    assert_eq!(report.refreshed, ["server"]);
    assert_eq!(report.postponed, ["embedding"]);

    let mut report = RefreshReport::default();
    let ran = restart_replaced(&computer, &mut report, "inactive", &[11, 12]);
    assert_eq!(
        ran,
        [
            "try-restart cortana-embedding.service",
            "try-restart cortana.service"
        ]
    );

    // Already restarted with a new definition, or somebody else's.
    let mut report = RefreshReport {
        refreshed: vec!["server"],
        postponed: Vec::new(),
        skipped: vec!["embedding"],
    };
    assert!(restart_replaced(&computer, &mut report, "inactive", &[11, 12]).is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_is_compared_with_the_program_now_in_its_place() {
    let directory = tempfile::tempdir().unwrap();
    let program = directory.path().join("program");
    std::fs::copy("/bin/sleep", &program).unwrap();
    let mut child = Command::new(&program).arg("30").spawn().unwrap();
    let before = runs_another_program(child.id(), &program);
    let new = directory.path().join("new");
    std::fs::copy("/bin/sleep", &new).unwrap();
    std::fs::rename(&new, &program).unwrap();
    let after = runs_another_program(child.id(), &program);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!before);
    assert!(after);
    assert!(!runs_another_program(child.id(), &program), "gone");
}

#[test]
fn nothing_installed_stays_so() {
    let computer = Computer::new();
    // A timer without its service, or the other way around, is not an installation.
    computer.write("cortana-sync.service", &computer.v0_96_service("sync"));
    let before = computer.snapshot();
    let report = computer.systemd(&target(), idle).unwrap();
    assert_eq!(report, RefreshReport::default());
    assert!(computer.commands().is_empty());
    assert_eq!(computer.snapshot(), before);
}

#[test]
fn foreign_and_edited_units_and_links_are_left_alone() {
    let computer = Computer::new();
    computer.install_v0_96();
    computer.write(
        "cortana.service",
        "[Service]\nExecStart=/usr/bin/something --else\nWorkingDirectory=/\nReadWritePaths=/srv\n",
    );
    let edited = |name: &str, from: &str, to: &str| {
        let body = computer.v0_96_service(name);
        assert!(body.contains(from));
        computer.write(systemd_service_unit(name), &body.replace(from, to));
    };
    edited("embedding", "RestartSec=5", "RestartSec=5\nNice=10");
    edited("backup", r#""14""#, r#""30""#);
    computer.write(
        "cortana-vault.timer",
        &v0_96_timer("vault").replace("RandomizedDelaySec=30", "RandomizedDelaySec=9"),
    );
    #[cfg(unix)]
    {
        let unit = computer.units().join("cortana-sync.service");
        std::fs::rename(&unit, computer.root.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(computer.root.path().join("elsewhere"), &unit).unwrap();
    }
    #[cfg(not(unix))]
    computer.write("cortana-sync.service", "[Service]\n");
    let before = computer.snapshot();
    let report = computer.systemd(&target(), idle).unwrap();
    assert_eq!(
        report.skipped,
        ["embedding", "server", "sync", "backup", "vault"]
    );
    assert!(report.refreshed.is_empty());
    assert!(computer.commands().is_empty());
    assert_eq!(computer.snapshot(), before);
}

#[test]
fn units_of_another_installation_or_configuration_are_left_alone() {
    let computer = Computer::new();
    computer.install_v0_96();
    let before = computer.snapshot();
    let other_config = Target {
        config: "/home/synthetic user/other/config.toml".into(),
        ..target()
    };
    // A development build, for which even a missing installation is not its own.
    let development = Target {
        executable: "/home/synthetic user/src/target/debug/cortana".into(),
        ..target()
    };
    for other in [&other_config, &development] {
        let report = computer.systemd(other, idle).unwrap();
        assert_eq!(report.skipped.len(), 5);
        assert!(computer.commands().is_empty());
        assert_eq!(computer.snapshot(), before);
    }

    // The installed executable is gone: a release build takes the units over.
    let moved = Target {
        executable: "/srv/new place/cortana".into(),
        adopt_missing: true,
        ..target()
    };
    let report = computer.systemd(&moved, idle).unwrap();
    assert_eq!(report.refreshed.len(), 5);
    let server = computer.read("cortana.service");
    assert!(server.contains("\nExecStart=\"/srv/new place/cortana\" "));
    assert!(server.contains(&format!("\nWorkingDirectory={}\n", computer.work())));

    // Another copy that exists keeps its services, so two copies never take turns.
    let copy = computer.root.path().join("cortana");
    std::fs::write(&copy, "").unwrap();
    assert!(!moved.owns(&copy.display().to_string()));
    assert!(moved.owns("/opt/cortana/cortana"));
    assert!(!moved.owns("/opt/other/program"));
}

#[test]
fn a_moved_installation_does_not_keep_a_folder_that_is_gone() {
    let computer = Computer::new();
    computer.write(
        "cortana.service",
        &computer
            .v0_96_service("server")
            .replace(&computer.work(), "/opt/cortana/removed"),
    );
    computer.systemd(&target(), idle).unwrap();
    let server = computer.read("cortana.service");
    assert!(server.contains("\nWorkingDirectory=/opt/cortana\n"));
}

#[test]
fn a_failed_reload_puts_the_units_back_and_does_not_retry() {
    let computer = Computer::new();
    computer.install_v0_96();
    let before = computer.snapshot();
    let error = computer
        .systemd(&target(), |command| match command {
            "daemon-reload" => refused("Access denied"),
            other => idle(other),
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("Access denied"), "{error:#}");
    assert_eq!(
        computer.commands(),
        [
            "show --property=ActiveState cortana-sync.service",
            "daemon-reload"
        ]
    );
    assert_eq!(computer.snapshot(), before);

    // Without a user manager nothing is written at all.
    computer
        .systemd(&target(), |_| refused("Failed to connect to bus"))
        .unwrap_err();
    assert_eq!(computer.commands().len(), 1);
    assert_eq!(computer.snapshot(), before);
}

#[test]
fn a_failed_restart_is_reported_after_the_other_units() {
    let computer = Computer::new();
    computer.install_v0_96();
    let error = computer
        .systemd(&target(), |command| match command {
            "try-restart cortana.service" => refused("Job failed"),
            other => idle(other),
        })
        .unwrap_err();
    assert!(format!("{error:#}").contains("cortana.service failed: Job failed"));
    assert_eq!(
        computer.commands().last().unwrap(),
        "try-restart cortana-vault.timer"
    );
    computer.systemd(&target(), idle).unwrap();
    assert!(computer.commands().is_empty());
}

#[test]
fn a_running_sync_keeps_its_embedding_service() {
    let computer = Computer::new();
    computer.install_v0_96();
    let syncing = |command: &str| match command.starts_with("show") {
        true => ran("ActiveState=activating\n"),
        false => ran(""),
    };
    let report = computer.systemd(&target(), syncing).unwrap();
    assert_eq!(report.postponed, ["embedding"]);
    assert_eq!(report.refreshed, ["server", "sync", "backup", "vault"]);
    assert!(
        computer
            .commands()
            .iter()
            .all(|command| !command.contains("embedding")
                && !command.contains("restart cortana-sync.service"))
    );
    let report = computer.systemd(&target(), idle).unwrap();
    assert_eq!(report.refreshed, ["embedding"]);
}

#[test]
fn a_saved_interval_and_a_moved_data_folder_reach_the_units() {
    let mut computer = Computer::new();
    computer.install_v0_96();
    computer.systemd(&target(), idle).unwrap();
    let hourly = Target {
        sync_seconds: Some(3_600),
        backup_seconds: Some(86_400),
        ..target()
    };
    let report = computer.systemd(&hourly, idle).unwrap();
    assert_eq!(report.refreshed, ["sync"]);
    assert_eq!(
        computer.commands()[1..],
        ["daemon-reload", "try-restart cortana-sync.timer"]
    );
    computer.config.data_dir = "/srv/data".into();
    let report = computer.systemd(&hourly, idle).unwrap();
    assert_eq!(report.refreshed.len(), 5);
    // The timers did not change, so their next runs stay.
    assert!(
        computer
            .commands()
            .iter()
            .all(|command| !command.contains("timer"))
    );
}

#[test]
fn quoted_systemd_values_read_back_or_are_refused() {
    let values = ["a b", r#"q"uo\te"#, "100% $HOME", "line\nbreak\r", ""];
    let list = values.map(systemd_quote).join(" ");
    assert_eq!(systemd_unquote_all(&list).unwrap(), values);
    for other in ["", "/plain", r#""a"  "b""#, r#""open"#, r#""50%h""#] {
        assert!(systemd_unquote_all(other).is_none(), "{other}");
    }
}

#[test]
fn temporary_copies_never_take_services_over() {
    for path in [
        "/tmp/.mount_CortanaAbc/usr/bin/cortana",
        "/run/user/1000/.mount_Cortana/cortana",
        "/private/var/folders/ab/AppTranslocation/X/d/Cortana.app/cortana",
        "/Volumes/Cortana/Cortana.app/cortana",
    ] {
        assert!(is_temporary_location(Path::new(path)), "{path}");
    }
    for path in ["/Applications/Cortana.app/cortana", "/opt/cortana/cortana"] {
        assert!(!is_temporary_location(Path::new(path)), "{path}");
    }
}

/// Which jobs launchd has loaded, and what it answers.
#[derive(Default)]
struct Launchd {
    /// Label and whether it has a process.
    loaded: RefCell<std::collections::BTreeMap<&'static str, bool>>,
    disabled: Option<&'static str>,
    /// How many `bootstrap` calls fail.
    broken: std::cell::Cell<u32>,
}

impl Launchd {
    fn with(loaded: &[(&'static str, bool)]) -> Self {
        Self {
            loaded: RefCell::new(loaded.iter().copied().collect()),
            ..Self::default()
        }
    }

    fn run(&self, arguments: &[&str]) -> Ran {
        let label = |path: &str| {
            LABELS
                .into_iter()
                .find(|label| path.contains(label))
                .unwrap()
        };
        let mut loaded = self.loaded.borrow_mut();
        match arguments {
            ["print", service] => match loaded.get(label(service)) {
                Some(true) => ran("state = running\n\tpid = 42\n"),
                Some(false) => ran("state = not running\n"),
                None => refused("Could not find service"),
            },
            ["print-disabled", DOMAIN] => ran(&self.disabled.map_or_else(String::new, |label| {
                format!("disabled services = {{\n\t\t\"{label}\" => disabled\n}}\n")
            })),
            ["bootout", service] => {
                loaded.remove(label(service));
                ran("")
            }
            ["bootstrap", DOMAIN, path] if self.broken.get() == 0 => {
                loaded.insert(label(path), true);
                ran("")
            }
            ["bootstrap", ..] => {
                self.broken.set(self.broken.get() - 1);
                refused("Bootstrap failed: 5")
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// macOS definitions of 0.96, whose text this version still writes, for a
/// data folder that has moved since.
fn installed_plists(computer: &mut Computer) {
    let command = |command: &[&str]| {
        [
            &[
                "/opt/cortana/cortana",
                "--config",
                "/home/synthetic user/.config/cortana/config.toml",
            ],
            command,
        ]
        .concat()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>()
    };
    for (label, arguments, schedule) in [
        (
            LABELS[0],
            command(&["embedding-service"]),
            Schedule::KeepAlive,
        ),
        (
            LABELS[1],
            command(&["serve", "--web-dir", "/a & b/<web>"]),
            Schedule::KeepAlive,
        ),
        (
            LABELS[2],
            command(&["sync", "--require-validation"]),
            Schedule::Interval(1_800),
        ),
        (
            LABELS[3],
            command(&["backup", "--keep", "14"]),
            Schedule::Interval(86_400),
        ),
    ] {
        let job = Job {
            label,
            arguments,
            schedule,
            writable_paths: Vec::new(),
        };
        let body = plist(
            &job,
            Path::new(&computer.work()),
            Path::new("/home/synthetic user/data/logs"),
        );
        computer.write(&format!("{label}.plist"), &body);
    }
    computer.config.data_dir = computer.root.path().join("moved");
}

#[test]
fn changed_plists_reload_loaded_jobs_and_leave_stopped_ones_stopped() {
    let mut computer = Computer::new();
    installed_plists(&mut computer);
    // Embedding was stopped by the owner; the backup is loaded and idle.
    let launchd = Launchd::with(&[(LABELS[1], true), (LABELS[2], true), (LABELS[3], false)]);
    let report = computer.launchd(&target(), &launchd).unwrap();
    // The running sync is not interrupted, and still uses the embedding service.
    assert_eq!(report.postponed, ["embedding", "sync"]);
    assert_eq!(report.refreshed, ["server", "backup"]);
    let commands = computer.commands();
    let plist = |label: &str| {
        computer
            .units()
            .join(format!("{label}.plist"))
            .display()
            .to_string()
    };
    for label in [LABELS[1], LABELS[3]] {
        assert!(commands.contains(&format!("bootout {DOMAIN}/{label}")));
        assert!(commands.contains(&format!("bootstrap {DOMAIN} {}", plist(label))));
    }
    assert!(!commands.contains(&format!("bootout {DOMAIN}/{}", LABELS[2])));

    // After the sync, the stopped embedding service gets its file and stays stopped.
    launchd.loaded.borrow_mut().insert(LABELS[2], false);
    let report = computer.launchd(&target(), &launchd).unwrap();
    assert_eq!(report.refreshed, ["embedding", "sync"]);
    assert!(!launchd.loaded.borrow().contains_key(LABELS[0]));
    for label in &LABELS[..4] {
        let body = computer.read(&format!("{label}.plist"));
        assert!(body.contains("/moved/logs/"), "{body}");
    }
    assert!(
        computer
            .read("ai.cortana.server.plist")
            .contains("<string>/a &amp; b/&lt;web&gt;</string>")
    );

    let report = computer.launchd(&target(), &launchd).unwrap();
    assert_eq!(report, RefreshReport::default());
    assert!(computer.commands().is_empty());
}

#[test]
fn plists_that_are_unchanged_edited_or_for_another_copy_are_left_alone() {
    let mut computer = Computer::new();
    installed_plists(&mut computer);
    let launchd = Launchd::with(&[(LABELS[1], true)]);
    let moved = std::mem::replace(
        &mut computer.config.data_dir,
        "/home/synthetic user/data".into(),
    );
    assert_eq!(
        computer.launchd(&target(), &launchd).unwrap(),
        RefreshReport::default()
    );
    computer.config.data_dir = moved;
    let other = Target {
        executable: "/srv/cortana".into(),
        ..target()
    };
    assert_eq!(
        computer.launchd(&other, &launchd).unwrap().skipped,
        ["embedding", "server", "sync", "backup"]
    );
    let edited = computer.read("ai.cortana.server.plist").replace(
        "    <key>ThrottleInterval</key>",
        "    <key>Nice</key>\n    <integer>5</integer>\n    <key>ThrottleInterval</key>",
    );
    computer.write("ai.cortana.server.plist", &edited);
    let report = computer.launchd(&target(), &launchd).unwrap();
    assert_eq!(report.skipped, ["server"]);
    assert_eq!(computer.read("ai.cortana.server.plist"), edited);
    assert!(
        computer
            .commands()
            .iter()
            .all(|command| !command.contains("server"))
    );
}

#[test]
fn a_disabled_launchd_job_is_not_unloaded_and_a_failed_load_goes_back() {
    let mut computer = Computer::new();
    installed_plists(&mut computer);
    let before = computer.read("ai.cortana.server.plist");
    for label in [LABELS[0], LABELS[2], LABELS[3]] {
        std::fs::remove_file(computer.units().join(format!("{label}.plist"))).unwrap();
    }
    let launchd = Launchd::with(&[(LABELS[1], true)]);
    launchd.broken.set(1);
    let error = computer.launchd(&target(), &launchd).unwrap_err();
    assert!(format!("{error:#}").contains("Bootstrap failed: 5"));
    assert_eq!(computer.read("ai.cortana.server.plist"), before);
    assert!(launchd.loaded.borrow().contains_key(LABELS[1]));

    let launchd = Launchd {
        disabled: Some(LABELS[1]),
        ..Launchd::with(&[(LABELS[1], true)])
    };
    let report = computer.launchd(&target(), &launchd).unwrap();
    assert_eq!(report.refreshed, ["server"]);
    assert!(
        computer
            .commands()
            .iter()
            .all(|command| command.starts_with("print"))
    );
}

fn task(command: &[&str], schedule: &str, interval: u64) -> Task {
    let command = [
        &[
            "--config",
            "/home/synthetic user/.config/cortana/config.toml",
        ],
        command,
    ]
    .concat()
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    Task {
        installed: true,
        running: false,
        own: true,
        executable: "/opt/cortana/cortana".into(),
        arguments: windows_command_line(&command),
        schedule: schedule.into(),
        interval,
    }
}

#[test]
fn windows_tasks_are_compared_with_what_this_version_registers() {
    let sync = || task(&["sync", "--require-validation"], "minutes", 30);
    let server = || task(&["serve", "--no-web"], "logon", 0);
    let decide = |name: &str, task: &Task, target: &Target| {
        plan(service_label(name).unwrap(), name, task, false, target).unwrap()
    };
    assert_eq!(decide("server", &server(), &target()), Plan::Nothing);
    assert_eq!(decide("sync", &sync(), &target()), Plan::Nothing);
    let absent: Task = serde_json::from_str(r#"{"installed":false}"#).unwrap();
    assert_eq!(decide("sync", &absent, &target()), Plan::Nothing);

    let daily = Target {
        sync_seconds: Some(86_400),
        ..target()
    };
    assert_eq!(
        decide("sync", &sync(), &daily),
        Plan::Replace {
            executable: "/opt/cortana/cortana".into(),
            arguments: sync().arguments,
            schedule: Some(WindowsSchedule::Days(1)),
            restart: false,
        }
    );
    let moved = Target {
        executable: "/srv/cortana".into(),
        adopt_missing: true,
        ..target()
    };
    assert_eq!(
        decide("sync", &sync(), &moved),
        Plan::Replace {
            executable: "/srv/cortana".into(),
            arguments: sync().arguments,
            schedule: None,
            restart: false,
        }
    );
    // A running service restarts; a running sync, and what it needs, waits.
    let running = |task: Task| Task {
        running: true,
        ..task
    };
    assert!(matches!(
        decide("server", &running(server()), &moved),
        Plan::Replace { restart: true, .. }
    ));
    assert_eq!(decide("sync", &running(sync()), &moved), Plan::Postpone);
    let embedding = task(&["embedding-service"], "logon", 0);
    assert_eq!(
        plan(LABELS[0], "embedding", &running(embedding), true, &moved).unwrap(),
        Plan::Postpone
    );

    let others = [
        Task {
            own: false,
            ..server()
        },
        Task {
            schedule: String::new(),
            ..server()
        },
        Task {
            arguments: "serve --no-web".into(),
            ..server()
        },
        task(&["serve", "--no-web", "--verbose"], "logon", 0),
    ];
    for other in &others {
        assert_eq!(decide("server", other, &moved), Plan::Skip, "{other:?}");
    }
    let elsewhere = Target {
        adopt_missing: false,
        ..moved
    };
    assert_eq!(decide("server", &server(), &elsewhere), Plan::Skip);
    let quoted = task(&["serve", "--web-dir", r#"C:\a "b"\web dir\"#], "logon", 0);
    assert_eq!(decide("server", &quoted, &target()), Plan::Nothing);
}

/// Programs here are text files that hold the version they would report.
fn written_version(program: &Path) -> Option<semver::Version> {
    semver::Version::parse(std::fs::read_to_string(program).ok()?.lines().next()?).ok()
}

struct AppImage {
    computer: Computer,
    program: PathBuf,
    copy: appimage::ServiceProgram,
    target: Target,
}

impl AppImage {
    /// An AppImage of this version on a computer whose services were installed
    /// from an AppImage that has quit.
    fn new() -> Self {
        let computer = Computer::new();
        let program = computer.root.path().join("cortana");
        std::fs::write(&program, format!("{}\nnew", env!("CARGO_PKG_VERSION"))).unwrap();
        let copy = appimage::ServiceProgram::within(&computer.root.path().join("data"));
        let target = Target {
            executable: copy.path().display().to_string(),
            adopt_missing: true,
            appimage_program: Some(program.clone()),
            ..target()
        };
        Self {
            computer,
            program,
            copy,
            target,
        }
    }

    fn refresh(&self, answer: impl Fn(&str) -> Ran) -> Result<RefreshReport> {
        let early = refresh_copy(
            &self.computer.config,
            &self.target,
            &self.computer.units(),
            &|arguments| Ok(answer(&arguments.join(" "))),
            (&self.program, &self.copy),
            &written_version,
        )?;
        match early {
            Some(report) => Ok(report),
            None => self.computer.systemd(&self.target, answer),
        }
    }

    fn copied(&self) -> String {
        std::fs::read_to_string(self.copy.path()).unwrap()
    }

    fn install_older_copy(&self, contents: &str) {
        std::fs::create_dir_all(self.copy.directory()).unwrap();
        std::fs::write(self.copy.path(), contents).unwrap();
    }
}

#[test]
fn services_that_point_into_a_closed_appimage_move_to_the_copy() {
    let image = AppImage::new();
    let mount = "/tmp/.mount_CortanAbc/usr/lib/cortana-desktop";
    let work = image.computer.work();
    for name in ["embedding", "server", "sync", "backup", "vault"] {
        let unit = image
            .computer
            .v0_96_service(name)
            .replace(
                "/opt/cortana/cortana",
                &format!("{mount}/Resources/app/sidecars/cortana"),
            )
            .replace(&work, &format!("{mount}/bin"));
        image.computer.write(systemd_service_unit(name), &unit);
        if is_scheduled(name) {
            image
                .computer
                .write(systemd_timer_unit(name), &v0_96_timer(name));
        }
    }

    let report = image.refresh(idle).unwrap();

    assert_eq!(report.refreshed.len(), 5, "{report:?}");
    assert_eq!(
        image.copied(),
        std::fs::read_to_string(&image.program).unwrap()
    );
    for (file, body) in image.computer.snapshot() {
        assert!(!body.contains(".mount_"), "{file}: {body}");
        if file.ends_with(".service") {
            let program = format!("ExecStart=\"{}\"", image.copy.path().display());
            let folder = format!("WorkingDirectory={}\n", image.copy.directory().display());
            assert!(body.contains(&program) && body.contains(&folder), "{body}");
        }
    }

    // The next launch, from another mount, has nothing left to do.
    assert_eq!(image.refresh(idle).unwrap(), RefreshReport::default());
}

#[test]
fn a_newer_appimage_replaces_the_copy_and_an_older_one_does_not() {
    let image = AppImage::new();
    image.install_older_copy("0.0.1\nold");
    // Nothing is installed, so nothing is copied.
    assert_eq!(image.refresh(idle).unwrap(), RefreshReport::default());
    assert_eq!(image.copied(), "0.0.1\nold");

    for name in ["server", "sync"] {
        let unit = image
            .computer
            .v0_96_service(name)
            .replace("/opt/cortana/cortana", &image.target.executable);
        image.computer.write(systemd_service_unit(name), &unit);
    }
    image
        .computer
        .write(systemd_timer_unit("sync"), &v0_96_timer("sync"));

    // A running sync still starts processes from the old file.
    let syncing = |command: &str| {
        ran(if command.starts_with("show") {
            "ActiveState=activating\n"
        } else {
            ""
        })
    };
    let before = image.computer.snapshot();
    assert_eq!(image.refresh(syncing).unwrap().postponed, ["sync"]);
    assert_eq!(image.copied(), "0.0.1\nold");
    assert_eq!(image.computer.snapshot(), before);

    image.refresh(idle).unwrap();
    assert!(image.copied().ends_with("new"));

    let newer = "9999.0.0\nnewer";
    image.install_older_copy(newer);
    let before = image.computer.snapshot();
    assert_eq!(image.refresh(idle).unwrap(), RefreshReport::default());
    assert_eq!(image.copied(), newer);
    assert_eq!(image.computer.snapshot(), before);

    // The file was lost while its services stayed.
    std::fs::remove_file(image.copy.path()).unwrap();
    image.refresh(idle).unwrap();
    assert!(image.copied().ends_with("new"));
}

#[test]
fn an_appimage_leaves_the_services_of_another_installation_alone() {
    let image = AppImage::new();
    image.computer.install_v0_96();
    // The other installation is still there.
    let image = AppImage {
        target: Target {
            adopt_missing: false,
            executable: image.copy.path().display().to_string(),
            appimage_program: image.target.appimage_program.clone(),
            ..target()
        },
        ..image
    };
    let before = image.computer.snapshot();
    let report = image.refresh(idle).unwrap();
    assert_eq!(report.skipped.len(), 5);
    assert!(!image.copy.directory().exists());
    assert_eq!(image.computer.snapshot(), before);
}

#[test]
fn a_copy_that_does_not_run_changes_nothing() {
    let image = AppImage::new();
    image.install_older_copy("0.0.1\nold");
    let unit = image
        .computer
        .v0_96_service("server")
        .replace("/opt/cortana/cortana", &image.target.executable);
    image.computer.write("cortana.service", &unit);
    std::fs::write(&image.program, "damaged").unwrap();
    let error = format!("{:#}", image.refresh(idle).unwrap_err());
    assert!(
        error.contains("copy Cortana out of the AppImage"),
        "{error}"
    );
    assert_eq!(image.copied(), "0.0.1\nold");
    assert_eq!(image.computer.read("cortana.service"), unit);
    assert_eq!(
        std::fs::read_dir(image.copy.directory()).unwrap().count(),
        1,
        "no half-written copy stays"
    );
}
