use std::path::Path;

use cortana_desktop_core::save_targets::{self, SaveKind};
use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, FilePath};
use tokio::sync::oneshot;

pub async fn pick<R: tauri::Runtime>(
    app: AppHandle<R>,
    kind: &str,
) -> Result<Option<String>, String> {
    let (sender, receiver) = oneshot::channel();
    let dialog = app.dialog().file();
    // There is no save dialog: for a save kind the user picks a folder and
    // core names the file, exactly as in the Electrobun shell.
    let save = SaveKind::parse(kind);
    match kind {
        _ if save.is_some() => dialog
            .set_title("Choose a folder for Cortana to save into")
            .pick_folder(move |path| {
                let _ = sender.send(path);
            }),
        "directory" => dialog
            .set_title("Choose a Cortana source directory")
            .pick_folder(move |path| {
                let _ = sender.send(path);
            }),
        "source-file" => dialog
            .set_title("Choose a file to index")
            .pick_file(move |path| {
                let _ = sender.send(path);
            }),
        "oauth-client" => dialog
            .set_title("Choose a Desktop OAuth client")
            .add_filter("OAuth client", &["json"])
            .pick_file(move |path| {
                let _ = sender.send(path);
            }),
        "settings-import" => dialog
            .set_title("Import redacted Cortana settings")
            .add_filter("Cortana settings", &["json"])
            .pick_file(move |path| {
                let _ = sender.send(path);
            }),
        "backup-import" => dialog
            .set_title("Restore a Cortana database backup")
            .add_filter("Cortana database backup", &["sqlite3"])
            .pick_file(move |path| {
                let _ = sender.send(path);
            }),
        "vault-export" => dialog
            .set_title("Choose an Obsidian vault directory")
            .pick_folder(move |path| {
                let _ = sender.send(path);
            }),
        _ => return Err("unsupported native path picker".into()),
    }
    let selected = receiver
        .await
        .map_err(|_| "native path picker closed unexpectedly".to_string())?;
    let Some(path) = selected.map(file_path).transpose()? else {
        return Ok(None);
    };
    match save {
        Some(save) => save_targets::save_path(Path::new(&path), save)
            .map(|path| Some(path.display().to_string())),
        None => Ok(Some(path)),
    }
}

fn file_path(path: FilePath) -> Result<String, String> {
    let path = path
        .into_path()
        .map_err(|error| format!("selected path is invalid: {error}"))?;
    validate_path(&path)?;
    Ok(path.display().to_string())
}

fn validate_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path.parent().is_none_or(|parent| parent.parent().is_none())
    {
        return Err("select an absolute path outside the filesystem root".into());
    }
    if path.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) {
        return Err("selected path must not contain relative components".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_paths_reject_roots_and_relative_components() {
        assert!(validate_path(Path::new("/Users/example/Documents")).is_ok());
        assert!(validate_path(Path::new("/Users")).is_err());
        assert!(validate_path(Path::new("../Documents")).is_err());
    }
}
