use super::*;

pub(crate) fn manage_acl(config: &Config, store: &Store, action: &AclAction) -> Result<()> {
    let (values, apply, force, quarantine_unmapped) = match action {
        AclAction::Plan {
            projects,
            quarantine_unmapped,
        } => (projects, false, false, *quarantine_unmapped),
        AclAction::Apply {
            projects,
            quarantine_unmapped,
            force,
        } => (projects, true, *force, *quarantine_unmapped),
    };
    let explicit_mappings = parse_project_acl_mappings(values)?;
    let public = store.public_acl_summary()?;
    let mut mappings = explicit_mappings.clone();
    if quarantine_unmapped {
        mappings.extend(
            public
                .iter()
                .filter(|summary| {
                    !explicit_mappings
                        .iter()
                        .any(|(project, _)| project == &summary.project)
                })
                .map(|summary| {
                    (
                        summary.project.clone(),
                        vec![QUARANTINE_ACL_LABEL.to_string()],
                    )
                }),
        );
    }
    let alignment_errors = acl_alignment_errors(config, &mappings);
    if apply {
        anyhow::ensure!(force, "ACL apply requires --force");
        anyhow::ensure!(
            !mappings.is_empty(),
            "ACL apply requires --project mappings"
        );
        anyhow::ensure!(
            alignment_errors.is_empty(),
            "configured source ACLs do not match the requested migration: {}",
            alignment_errors.join("; ")
        );
        let changed = store.backfill_project_acls(&mappings)?;
        println!(
            "{}",
            serde_json::json!({
                "applied": true,
                "documents_changed": changed,
                "corpus_revision": store.corpus_revision()?,
                "remaining_public": store.public_acl_summary()?,
                "quarantine_unmapped": quarantine_unmapped,
            })
        );
        return Ok(());
    }
    let proposed = mappings
        .iter()
        .map(|(project, labels)| {
            let documents = public
                .iter()
                .find(|summary| &summary.project == project)
                .map_or(0, |summary| summary.documents);
            serde_json::json!({
                "project": project,
                "labels": labels,
                "documents": documents,
            })
        })
        .collect::<Vec<_>>();
    let unmapped_public = public
        .iter()
        .filter(|summary| {
            !explicit_mappings
                .iter()
                .any(|(project, _)| project == &summary.project)
        })
        .map(|summary| summary.project.clone())
        .collect::<Vec<_>>();
    println!(
        "{}",
        serde_json::json!({
            "applied": false,
            "public": public,
            "proposed": proposed,
            "source_alignment_errors": alignment_errors,
            "quarantine_unmapped": quarantine_unmapped,
            "unmapped_public": unmapped_public,
        })
    );
    Ok(())
}

fn parse_project_acl_mappings(values: &[String]) -> Result<Vec<(String, Vec<String>)>> {
    let mut mappings = Vec::new();
    for value in values {
        let (project, labels) = value.split_once('=').with_context(|| {
            format!("invalid ACL mapping {value}; expected PROJECT=LABEL[,LABEL]")
        })?;
        let project = project.trim();
        anyhow::ensure!(!project.is_empty(), "ACL project must not be empty");
        anyhow::ensure!(
            !mappings.iter().any(|(existing, _)| existing == project),
            "duplicate ACL project mapping {project}"
        );
        let mut labels = labels
            .split(',')
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        labels.sort();
        labels.dedup();
        anyhow::ensure!(!labels.is_empty(), "ACL labels must not be empty");
        anyhow::ensure!(
            !labels.iter().any(|label| label == "*"),
            "ACL migration cannot assign the reserved owner wildcard"
        );
        anyhow::ensure!(
            !labels.iter().any(|label| label == QUARANTINE_ACL_LABEL),
            "ACL migration cannot assign the reserved quarantine label"
        );
        mappings.push((project.to_string(), labels));
    }
    Ok(mappings)
}

fn acl_alignment_errors(config: &Config, mappings: &[(String, Vec<String>)]) -> Vec<String> {
    let mut errors = Vec::new();
    for source in &config.sources {
        let Some((_, expected)) = mappings
            .iter()
            .find(|(project, _)| project == &source.project)
        else {
            continue;
        };
        let configured = source.effective_acl();
        if &configured != expected {
            errors.push(format!(
                "{} has acl={configured:?}, expected {expected:?}",
                source.name
            ));
        }
    }
    errors
}
