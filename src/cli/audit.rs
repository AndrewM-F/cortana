use super::*;

pub(crate) fn manage_audit(config: &Config, store: &Store, action: &AuditAction) -> Result<()> {
    match action {
        AuditAction::Export {
            output,
            format,
            limit,
            force,
        } => {
            let limit = limit.unwrap_or(config.auth.audit_max_events);
            anyhow::ensure!(
                limit <= MAX_AUDIT_EXPORT_EVENTS,
                "audit export limit cannot exceed {MAX_AUDIT_EXPORT_EVENTS} events"
            );
            let events = store.audit_events_for_export(limit)?;
            let count = events.len();
            if let Some(path) = output {
                reject_symlink_path(path)?;
                anyhow::ensure!(
                    *force || !path.exists(),
                    "audit export destination already exists: {}; rerun with --force",
                    path.display()
                );
                let mut options = std::fs::OpenOptions::new();
                options.write(true);
                if *force {
                    options.create(true).truncate(true);
                } else {
                    options.create_new(true);
                }
                configure_no_follow(&mut options);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let file = options
                    .open(path)
                    .with_context(|| format!("failed to create audit export {}", path.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                }
                let mut writer = std::io::BufWriter::new(file);
                write_audit_export(&mut writer, &events, *format)?;
                writer.flush()?;
                println!("audit export wrote {count} events: {}", path.display());
            } else {
                let mut writer = std::io::BufWriter::new(std::io::stdout());
                write_audit_export(&mut writer, &events, *format)?;
                writer.flush()?;
            }
            Ok(())
        }
    }
}

fn write_audit_export(
    writer: &mut impl Write,
    events: &[cortana::store::AuditEvent],
    format: AuditExportFormat,
) -> Result<()> {
    match format {
        AuditExportFormat::Json => {
            serde_json::to_writer_pretty(&mut *writer, events)?;
            writeln!(writer)?;
        }
        AuditExportFormat::Jsonl => {
            for event in events {
                serde_json::to_writer(&mut *writer, event)?;
                writeln!(writer)?;
            }
        }
    }
    Ok(())
}
