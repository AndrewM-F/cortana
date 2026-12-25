//! Bring installed service definitions up to date after an update.
//!
//! `install` writes the definitions once, so a release that changes them
//! leaves installed computers on the old text. This reads each installed
//! definition back, renders it again as this version would, and replaces it
//! only when it differs. It never installs, enables or starts anything.
//!
//! On Linux it also restarts a running service whose program was replaced:
//! an update that leaves the definitions alone would otherwise leave the old
//! program running until the next login.
//!
//! No definition carries an ownership mark, so a definition counts as
//! Cortana's only when putting the values read from it back into a template
//! Cortana has shipped gives the same text. One edited by hand therefore stays
//! as it is. A release that changes a template must keep the previous one
//! here, as [`systemd_timer_versions`] does.

use super::*;

pub struct RefreshOptions<'a> {
    pub config: &'a Path,
    /// Intervals the owner chose since the install; `None` keeps the installed one.
    pub sync_seconds: Option<u64>,
    pub backup_seconds: Option<u64>,
}

/// Service names by what happened to them. A service that is not installed or
/// is already up to date is in no list.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct RefreshReport {
    pub refreshed: Vec<&'static str>,
    /// Out of date, but in use by a running job; the next refresh retries.
    pub postponed: Vec<&'static str>,
    /// Written by something else, or for another Cortana installation.
    pub skipped: Vec<&'static str>,
}

/// Replace every out-of-date definition of this installation.
pub fn refresh(config: &Config, options: &RefreshOptions<'_>) -> Result<RefreshReport> {
    let Some(target) = Target::current(options)? else {
        return Ok(RefreshReport::default());
    };
    #[cfg(target_os = "windows")]
    if cfg!(target_os = "windows") {
        return windows::refresh(&target);
    }
    if cfg!(target_os = "linux") {
        let directory = systemd_unit_directory()?;
        let run =
            |arguments: &[&str]| Ran::command("systemctl", &[&["--user"], arguments].concat());
        if let Some(running) = &target.appimage_program {
            let copy = appimage::ServiceProgram::locate()?;
            let version = &appimage::reported_version;
            if let Some(report) =
                refresh_copy(config, &target, &directory, &run, (running, &copy), version)?
            {
                return Ok(report);
            }
        }
        let mut report = refresh_systemd(config, &target, &directory, &run)?;
        restart_replaced_programs(&directory, &mut report, &run, &|pid| {
            runs_another_program(pid, Path::new(&target.executable))
        })?;
        return Ok(report);
    }
    if cfg!(target_os = "macos") {
        return refresh_launchd(
            config,
            &target,
            &launch_agents_directory()?,
            &launch_domain()?,
            &|arguments| Ran::command("launchctl", arguments),
        );
    }
    Ok(RefreshReport::default())
}

/// The installed services whose definition [`refresh`] would replace. Reads
/// files only, so it knows nothing about Windows, which keeps its tasks elsewhere.
pub fn outdated(config: &Config, config_path: &Path) -> Result<Vec<&'static str>> {
    let options = RefreshOptions {
        config: config_path,
        sync_seconds: None,
        backup_seconds: None,
    };
    let Some(target) = Target::current(&options)? else {
        return Ok(Vec::new());
    };
    let mut report = RefreshReport::default();
    let names = if cfg!(target_os = "linux") {
        plan_systemd(config, &target, &systemd_unit_directory()?, &mut report)?
            .iter()
            .map(|change| change.name)
            .collect()
    } else if cfg!(target_os = "macos") {
        plan_launchd(config, &target, &launch_agents_directory()?, &mut report)?
            .iter()
            .map(|change| change.name)
            .collect()
    } else {
        Vec::new()
    };
    Ok(names)
}

/// The installation and configuration that definitions are rendered for.
struct Target {
    executable: String,
    config: PathBuf,
    /// Whether definitions of an installation that is gone may move to this one.
    adopt_missing: bool,
    /// The running program when it is inside an AppImage; `executable` is then
    /// the copy its services run.
    appimage_program: Option<PathBuf>,
    sync_seconds: Option<u64>,
    backup_seconds: Option<u64>,
}

impl Target {
    /// `None` without a configuration file, which every installed service has.
    fn current(options: &RefreshOptions<'_>) -> Result<Option<Self>> {
        if !options.config.is_file() {
            return Ok(None);
        }
        let running = std::env::current_exe()?.canonicalize()?;
        let appimage_program =
            appimage::is_inside_running_appimage(&running).then(|| running.clone());
        let executable = if appimage_program.is_some() {
            appimage::ServiceProgram::locate()?.path().to_path_buf()
        } else {
            running
        };
        Ok(Some(Self {
            // A development build must not take over the services of an app
            // that is only being replaced or moved right now.
            adopt_missing: !cfg!(debug_assertions) && !is_temporary_location(&executable),
            executable: executable.display().to_string(),
            appimage_program,
            config: options.config.canonicalize()?,
            sync_seconds: options.sync_seconds,
            backup_seconds: options.backup_seconds,
        }))
    }

    /// Whether `executable` is this installation, now or before it was moved.
    fn owns(&self, executable: &str) -> bool {
        let installed = Path::new(executable);
        executable == self.executable
            || (self.adopt_missing
                && installed.is_absolute()
                && installed.file_name() == Path::new(&self.executable).file_name()
                && matches!(installed.try_exists(), Ok(false)))
    }

    /// The folder a job starts in: the installed one, or the executable's
    /// folder when it went away with the old installation.
    fn replaced_working_directory(&self, installed: &Path) -> Option<PathBuf> {
        (!installed.is_dir())
            .then(|| Path::new(&self.executable).parent().map(Path::to_path_buf))
            .flatten()
    }
}

/// Mounted images and per-launch copies: a definition must not point there.
fn is_temporary_location(executable: &Path) -> bool {
    executable.starts_with(std::env::temp_dir())
        || [
            "/tmp",
            "/var/tmp",
            "/private/tmp",
            "/private/var/folders",
            "/Volumes",
        ]
        .iter()
        .any(|root| executable.starts_with(root))
        || executable.components().any(|part| {
            let part = part.as_os_str().to_string_lossy();
            part == "AppTranslocation" || part.starts_with(".mount_")
        })
}

/// How a service manager command ended.
struct Ran {
    succeeded: bool,
    output: String,
}

impl Ran {
    fn command(program: &str, arguments: &[&str]) -> Result<Self> {
        let output = Command::new(program)
            .args(arguments)
            .output()
            .with_context(|| format!("run {program} {}", arguments.join(" ")))?;
        let succeeded = output.status.success();
        Ok(Self {
            succeeded,
            output: if succeeded {
                String::from_utf8_lossy(&output.stdout).into_owned()
            } else {
                bounded_command_error(&output.stderr)
            },
        })
    }

    fn checked(self, action: &str) -> Result<String> {
        anyhow::ensure!(self.succeeded, "{action} failed: {}", self.output);
        Ok(self.output)
    }
}

type Run<'a> = &'a dyn Fn(&[&str]) -> Result<Ran>;

/// The job this version would install in place of one with these `arguments`,
/// or `None` when Cortana did not write them for this installation.
fn current_job(
    label: &str,
    arguments: &[String],
    seconds: Option<u64>,
    target: &Target,
) -> Option<Job> {
    let [executable, flag, config, command @ ..] = arguments else {
        return None;
    };
    if flag != "--config" || Path::new(config) != target.config || !target.owns(executable) {
        return None;
    }
    let installed = known_job(label, &arguments[..3], command, seconds, target)?;
    if installed.arguments != arguments {
        return None;
    }
    let seconds = match label {
        "ai.cortana.sync" => target.sync_seconds,
        "ai.cortana.backup" => target.backup_seconds,
        _ => None,
    }
    .or(seconds);
    let common = [target.executable.clone(), flag.clone(), config.clone()];
    known_job(label, &common, command, seconds, target)
}

/// The job `install` creates for `label` with the choices found in `command`.
fn known_job(
    label: &str,
    common: &[String],
    command: &[String],
    seconds: Option<u64>,
    target: &Target,
) -> Option<Job> {
    let web_dir = match command {
        [_, flag, directory] if flag == "--web-dir" => Some(Path::new(directory)),
        _ => None,
    };
    let (vault_output, workspaces) = match command {
        [_, output, workspaces @ ..] if label == "ai.cortana.vault" => {
            (Some(Path::new(output)), workspaces)
        }
        _ => (None, Default::default()),
    };
    let vault_workspaces = workspaces
        .iter()
        .skip(1)
        .step_by(2)
        .cloned()
        .collect::<Vec<_>>();
    let seconds = seconds.unwrap_or_default();
    configured_jobs(
        common,
        web_dir,
        &JobOptions {
            config: &target.config,
            sync_seconds: seconds,
            backup_seconds: seconds,
            install_embedding: true,
            install_sync: true,
            no_web: web_dir.is_none(),
            vault_output,
            vault_workspaces: &vault_workspaces,
            vault_seconds: seconds,
        },
    )
    .into_iter()
    .find(|job| job.label == label)
}

/// One definition file and what it held before.
struct Definition {
    path: PathBuf,
    installed: String,
    current: String,
}

impl Definition {
    fn changed(&self) -> bool {
        self.installed != self.current
    }
}

fn is_scheduled(name: &str) -> bool {
    matches!(name, "sync" | "backup" | "vault")
}

/// The text of a regular file; `None` for anything else, links included.
fn read_definition(path: &Path) -> Result<Option<String>> {
    if regular_service_definition(path) != Some(true) {
        return Ok(None);
    }
    match std::fs::read_to_string(path) {
        Ok(body) => Ok(Some(body)),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

struct SystemdChange {
    name: &'static str,
    /// The service, then its timer when it has one.
    definitions: Vec<Definition>,
}

fn plan_systemd(
    config: &Config,
    target: &Target,
    directory: &Path,
    report: &mut RefreshReport,
) -> Result<Vec<SystemdChange>> {
    let mut changes = Vec::new();
    for (name, label) in managed_services() {
        let path = directory.join(systemd_service_unit(name));
        let Some(service) = read_definition(&path)? else {
            // A link is somebody's own arrangement; an absent file is not installed.
            if path.symlink_metadata().is_ok() {
                report.skipped.push(name);
            }
            continue;
        };
        let timer = if is_scheduled(name) {
            let path = directory.join(systemd_timer_unit(name));
            match read_definition(&path)? {
                Some(body) => Some((path, body)),
                None => continue,
            }
        } else {
            None
        };
        let current = current_systemd_units(
            config,
            target,
            name,
            label,
            &service,
            timer.as_ref().map(|(_, body)| body.as_str()),
        );
        let Some((current_service, current_timer)) = current else {
            report.skipped.push(name);
            continue;
        };
        let mut definitions = vec![Definition {
            path,
            installed: service,
            current: current_service,
        }];
        if let (Some((path, installed)), Some(current)) = (timer, current_timer) {
            definitions.push(Definition {
                path,
                installed,
                current,
            });
        }
        if definitions.iter().any(Definition::changed) {
            changes.push(SystemdChange { name, definitions });
        }
    }
    Ok(changes)
}

/// The service and timer this version writes in place of the installed ones.
fn current_systemd_units(
    config: &Config,
    target: &Target,
    name: &str,
    label: &str,
    service: &str,
    timer: Option<&str>,
) -> Option<(String, Option<String>)> {
    let value = |body: &str, key: &str| {
        body.lines()
            .find_map(|line| line.strip_prefix(key))
            .map(str::to_owned)
    };
    let command = value(service, "ExecStart=")?;
    let working_directory = value(service, "WorkingDirectory=")?;
    let writable_paths = value(service, "ReadWritePaths=")?;
    systemd_unquote_all(&writable_paths)?;
    if service != systemd_service_template(name, &command, &working_directory, &writable_paths) {
        return None;
    }
    let seconds = match timer {
        Some(timer) => {
            let seconds = value(timer, "OnUnitActiveSec=")?
                .strip_suffix('s')?
                .parse()
                .ok()?;
            if !systemd_timer_versions(name, seconds).contains(&timer.to_owned()) {
                return None;
            }
            Some(seconds)
        }
        None => None,
    };
    let job = current_job(label, &systemd_unquote_all(&command)?, seconds, target)?;
    let folder = PathBuf::from(working_directory.replace("%%", "%"));
    let working_directory = match target.replaced_working_directory(&folder) {
        Some(folder) => systemd_working_directory(&folder).ok()?,
        None => working_directory,
    };
    let timer = match job.schedule {
        Schedule::Interval(seconds) => Some(systemd_timer_unit_body(name, seconds)),
        Schedule::KeepAlive => None,
    };
    Some((
        systemd_service_unit_body(config, &job, name, &working_directory),
        timer,
    ))
}

/// A timer as each release so far wrote it, the current one first.
fn systemd_timer_versions(name: &str, seconds: u64) -> [String; 2] {
    let current = systemd_timer_unit_body(name, seconds);
    // Up to 0.96 the first run counted from boot.
    let from_boot = current.replace("\nOnActiveSec=5m\n", "\nOnBootSec=5m\n");
    [current, from_boot]
}

/// The values of a list `systemd_quote` wrote; `None` for any other text.
fn systemd_unquote_all(list: &str) -> Option<Vec<String>> {
    let mut values = Vec::new();
    let mut characters = list.chars();
    loop {
        if characters.next()? != '"' {
            return None;
        }
        let mut value = String::new();
        loop {
            match characters.next()? {
                '"' => break,
                '\\' => value.push(match characters.next()? {
                    'n' => '\n',
                    'r' => '\r',
                    other => other,
                }),
                doubled @ ('%' | '$') => {
                    characters.next()?;
                    value.push(doubled);
                }
                other => value.push(other),
            }
        }
        values.push(value);
        match characters.next() {
            None => break,
            Some(' ') => {}
            Some(_) => return None,
        }
    }
    let quoted = values
        .iter()
        .map(|value| systemd_quote(value))
        .collect::<Vec<_>>()
        .join(" ");
    (quoted == list).then_some(values)
}

fn refresh_systemd(
    config: &Config,
    target: &Target,
    directory: &Path,
    run: Run<'_>,
) -> Result<RefreshReport> {
    let mut report = RefreshReport::default();
    let mut changes = plan_systemd(config, target, directory, &mut report)?;
    if changes.is_empty() {
        return Ok(report);
    }
    // Asked before any file changes, so an unreachable user manager changes nothing.
    let syncing = is_syncing(run)?;
    // A running sync embeds through this service, so restarting it would fail the sync.
    if syncing && changes.iter().any(|change| change.name == "embedding") {
        changes.retain(|change| change.name != "embedding");
        report.postponed.push("embedding");
    }
    if changes.is_empty() {
        return Ok(report);
    }
    if changes.iter().any(|change| change.name == "embedding") {
        create_model_cache()?;
    }
    let definitions = || {
        changes
            .iter()
            .flat_map(|change| &change.definitions)
            .filter(|definition| definition.changed())
    };
    let applied = definitions()
        .try_for_each(|definition| {
            atomic_write(&definition.path, definition.current.as_bytes())
                .with_context(|| format!("write {}", definition.path.display()))
        })
        .and_then(|()| run(&["daemon-reload"])?.checked("systemctl --user daemon-reload"));
    if let Err(error) = applied {
        // Back to the old text, so the next refresh still sees the difference.
        for definition in definitions() {
            atomic_write(&definition.path, definition.installed.as_bytes())
                .with_context(|| format!("restore {}", definition.path.display()))?;
        }
        return Err(error);
    }
    let mut failures = Vec::new();
    for change in &changes {
        report.refreshed.push(change.name);
        // A scheduled service is a one-time job that reads its definition at
        // its next run. Its timer must restart, or it can end up without one.
        let unit = if !is_scheduled(change.name) {
            systemd_service_unit(change.name)
        } else if change.definitions[1].changed() {
            systemd_timer_unit(change.name)
        } else {
            continue;
        };
        // Only restarts a unit that is running now.
        if let Err(error) = run(&["try-restart", unit])
            .and_then(|ran| ran.checked(&format!("systemctl --user try-restart {unit}")))
        {
            failures.push(format!("{error:#}"));
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "service definitions are up to date, but {}",
        failures.join("; ")
    );
    Ok(report)
}

/// Bring the copy that an AppImage's services run up to the running AppImage,
/// when this installation has services. A report means that the services must
/// stay as they are for now.
fn refresh_copy(
    config: &Config,
    target: &Target,
    directory: &Path,
    run: Run<'_>,
    (running, copy): (&Path, &appimage::ServiceProgram),
    version: appimage::ReadVersion<'_>,
) -> Result<Option<RefreshReport>> {
    let mut report = RefreshReport::default();
    plan_systemd(config, target, directory, &mut report)?;
    let has_services = managed_services().any(|(name, _)| {
        directory.join(systemd_service_unit(name)).is_file() && !report.skipped.contains(&name)
    });
    if !has_services {
        return Ok(None);
    }
    match copy.state(running, version)? {
        appimage::CopyState::Current => return Ok(None),
        // An older AppImage may not read what the newer one already stored.
        appimage::CopyState::Newer => return Ok(Some(report)),
        // A running sync starts more processes from this file.
        appimage::CopyState::Outdated if is_syncing(run)? => {
            report.postponed.push("sync");
            return Ok(Some(report));
        }
        appimage::CopyState::Outdated | appimage::CopyState::Missing => {}
    }
    copy.replace(running, version)?;
    Ok(None)
}

fn is_syncing(run: Run<'_>) -> Result<bool> {
    let sync = run(&[
        "show",
        "--property=ActiveState",
        systemd_service_unit("sync"),
    ])?
    .checked("systemctl --user show")?;
    Ok(!matches!(
        sync.trim().strip_prefix("ActiveState="),
        Some("inactive" | "failed")
    ))
}

/// Restart the running services that still execute the program from before the
/// update. Scheduled ones start the new program at their next run anyway.
fn restart_replaced_programs(
    directory: &Path,
    report: &mut RefreshReport,
    run: Run<'_>,
    replaced: &dyn Fn(u32) -> bool,
) -> Result<()> {
    for name in ["embedding", "server"] {
        let settled = [&report.refreshed, &report.postponed, &report.skipped]
            .iter()
            .any(|names| names.contains(&name));
        let unit = systemd_service_unit(name);
        if settled || read_definition(&directory.join(unit))?.is_none() {
            continue;
        }
        let shown = run(&["show", "--property=MainPID", unit])?.checked("systemctl --user show")?;
        let pid = shown
            .trim()
            .strip_prefix("MainPID=")
            .and_then(|pid| pid.parse().ok())
            .unwrap_or(0);
        if pid == 0 || !replaced(pid) {
            continue;
        }
        if name == "embedding" && is_syncing(run)? {
            report.postponed.push(name);
            continue;
        }
        run(&["try-restart", unit])?.checked(&format!("systemctl --user try-restart {unit}"))?;
        report.refreshed.push(name);
    }
    Ok(())
}

/// Whether the process runs another file than the one now at `executable`.
/// Not known, as for a process that just ended, counts as no.
#[cfg(unix)]
fn runs_another_program(pid: u32, executable: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let file = |path: &Path| {
        std::fs::metadata(path)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
    };
    // The link leads to the running file even after it was replaced or deleted.
    match (
        file(Path::new(&format!("/proc/{pid}/exe"))),
        file(executable),
    ) {
        (Some(running), Some(current)) => running != current,
        _ => false,
    }
}

#[cfg(not(unix))]
fn runs_another_program(_pid: u32, _executable: &Path) -> bool {
    false
}

struct LaunchdChange {
    name: &'static str,
    label: &'static str,
    definition: Definition,
}

fn plan_launchd(
    config: &Config,
    target: &Target,
    directory: &Path,
    report: &mut RefreshReport,
) -> Result<Vec<LaunchdChange>> {
    let mut changes = Vec::new();
    for (name, label) in managed_services() {
        let path = directory.join(format!("{label}.plist"));
        let Some(installed) = read_definition(&path)? else {
            if path.symlink_metadata().is_ok() {
                report.skipped.push(name);
            }
            continue;
        };
        let Some(current) = current_plist(config, target, name, label, &installed) else {
            report.skipped.push(name);
            continue;
        };
        let definition = Definition {
            path,
            installed,
            current,
        };
        if definition.changed() {
            changes.push(LaunchdChange {
                name,
                label,
                definition,
            });
        }
    }
    Ok(changes)
}

/// The plist this version writes in place of the installed one.
fn current_plist(
    config: &Config,
    target: &Target,
    name: &str,
    label: &'static str,
    installed: &str,
) -> Option<String> {
    let (_, after) = installed.split_once("    <array>\n")?;
    let (arguments, _) = after.split_once("\n    </array>")?;
    let arguments = arguments
        .lines()
        .map(plist_string)
        .collect::<Option<Vec<_>>>()?;
    let value = |key: &str| {
        let key = format!("    <key>{key}</key>");
        let mut lines = installed.lines();
        lines.find(|line| *line == key)?;
        lines.next()
    };
    let working_directory = PathBuf::from(plist_string(value("WorkingDirectory")?)?);
    let log = PathBuf::from(plist_string(value("StandardOutPath")?)?);
    let seconds = if is_scheduled(name) {
        let seconds = value("StartInterval")?
            .trim()
            .strip_prefix("<integer>")?
            .strip_suffix("</integer>")?;
        Some(seconds.parse().ok()?)
    } else {
        None
    };
    let written = Job {
        label,
        arguments,
        schedule: seconds.map_or(Schedule::KeepAlive, Schedule::Interval),
        writable_paths: Vec::new(),
    };
    if installed != plist(&written, &working_directory, log.parent()?) {
        return None;
    }
    let job = current_job(label, &written.arguments, seconds, target)?;
    let working_directory = target
        .replaced_working_directory(&working_directory)
        .unwrap_or(working_directory);
    Some(plist(
        &job,
        &working_directory,
        &config.data_dir.join("logs"),
    ))
}

fn plist_string(line: &str) -> Option<String> {
    let value = line
        .trim_start()
        .strip_prefix("<string>")?
        .strip_suffix("</string>")?;
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

fn refresh_launchd(
    config: &Config,
    target: &Target,
    directory: &Path,
    domain: &str,
    run: Run<'_>,
) -> Result<RefreshReport> {
    let mut report = RefreshReport::default();
    let changes = plan_launchd(config, target, directory, &mut report)?;
    if changes.is_empty() {
        return Ok(report);
    }
    std::fs::create_dir_all(config.data_dir.join("logs"))?;
    let has_process = |ran: &Ran| ran.succeeded && parse_launchctl_status(&ran.output).1.is_some();
    let mut failures = Vec::new();
    for change in &changes {
        let result = (|| -> Result<bool> {
            let service = format!("{domain}/{}", change.label);
            let job = run(&["print", &service])?;
            // launchd reads a definition only when it loads the job, and
            // unloading ends a running sync, backup or export. A running sync
            // also needs the embedding service.
            let in_use = if is_scheduled(change.name) {
                has_process(&job)
            } else {
                change.name == "embedding"
                    && has_process(&run(&["print", &format!("{domain}/{}", LABELS[2])])?)
            };
            if in_use {
                return Ok(false);
            }
            let write = |body: &str| {
                atomic_write(&change.definition.path, body.as_bytes())
                    .with_context(|| format!("write {}", change.definition.path.display()))
            };
            // A stopped job is not loaded, and launchd refuses to load a
            // disabled one again: both only get the new file.
            if !job.succeeded || launchd_disabled(change.label, domain, run)? {
                write(&change.definition.current)?;
                return Ok(true);
            }
            unload(&service, run)?;
            let load = || {
                let path = change.definition.path.display().to_string();
                run(&["bootstrap", domain, &path])?.checked("launchctl bootstrap")
            };
            if let Err(error) = write(&change.definition.current).and_then(|()| load()) {
                // Keep the service running as it was; the next refresh retries.
                write(&change.definition.installed)?;
                load().context("load the previous definition again")?;
                return Err(error);
            }
            Ok(true)
        })();
        match result {
            Ok(true) => report.refreshed.push(change.name),
            Ok(false) => report.postponed.push(change.name),
            Err(error) => failures.push(format!("{}: {error:#}", change.name)),
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "refresh service definitions: {}",
        failures.join("; ")
    );
    Ok(report)
}

fn launchd_disabled(label: &str, domain: &str, run: Run<'_>) -> Result<bool> {
    let disabled = run(&["print-disabled", domain])?.checked("launchctl print-disabled")?;
    let entry = format!("\"{label}\" => ");
    Ok(disabled
        .lines()
        .find_map(|line| line.trim().strip_prefix(&entry))
        .is_some_and(|state| matches!(state, "disabled" | "true")))
}

fn unload(service: &str, run: Run<'_>) -> Result<()> {
    run(&["bootout", service])?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while run(&["print", service])?.succeeded {
        anyhow::ensure!(
            Instant::now() < deadline,
            "launchctl job did not unload: {service}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
mod windows;

#[cfg(test)]
mod tests;
