use super::*;

pub(crate) fn manage_fleet(config: &Config, store: &Store, action: &FleetAction) -> Result<()> {
    use cortana::fleet;
    match action {
        FleetAction::Issue {
            audience,
            job_id,
            capability,
            workspace,
            source_scope,
            credential_reference,
            ttl_seconds,
            max_documents,
            max_bytes,
            recovery_key_env,
        } => {
            let registry = cortana::device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let token = fleet::issue_task_grant(
                store,
                &registry,
                &recovery,
                &fleet::TaskGrantRequest {
                    audience: audience.clone(),
                    job_id: job_id.clone(),
                    capability: capability.clone(),
                    workspace: workspace.clone(),
                    source_scope: source_scope.clone(),
                    credential_reference: credential_reference.clone(),
                    ttl_seconds: *ttl_seconds,
                    max_documents: *max_documents,
                    max_bytes: *max_bytes,
                },
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&token)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        FleetAction::Verify { token_file } => {
            let raw = std::fs::read_to_string(token_file)
                .with_context(|| format!("failed to read grant {}", token_file.display()))?;
            let token: fleet::TaskGrant = serde_json::from_str(&raw)
                .with_context(|| format!("grant {} is not valid JSON", token_file.display()))?;
            let registry = cortana::device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let claims = fleet::verify_task_grant(store, &registry, &token, chrono::Utc::now())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&claims)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
    }
    let _ = config;
    Ok(())
}

pub(crate) fn manage_tenant(action: &TenantAction) -> Result<()> {
    use cortana::tenant::{TenantControlPlane, TenantRecord};
    fn control(registry: &std::path::Path) -> Result<TenantControlPlane> {
        TenantControlPlane::open(registry)
    }
    fn print_record(record: &TenantRecord) -> Result<()> {
        println!(
            "{}",
            serde_json::to_string_pretty(record)
                .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
        );
        Ok(())
    }
    match action {
        TenantAction::Provision {
            registry,
            name,
            residency,
            source_of_truth,
            store_path,
            max_documents,
            storage_quota_bytes,
            retention_days,
        } => {
            let record = control(registry)?.provision(&cortana::tenant::ProvisionRequest {
                name: name.clone(),
                residency: residency.clone(),
                source_of_truth: source_of_truth.clone(),
                store_path: store_path.clone(),
                max_documents: *max_documents,
                storage_quota_bytes: *storage_quota_bytes,
                retention_days: *retention_days,
            })?;
            print_record(&record)?;
        }
        TenantAction::List { registry } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&control(registry)?.list()?)?
            );
        }
        TenantAction::Suspend {
            registry,
            tenant_id,
        } => {
            print_record(&control(registry)?.suspend(tenant_id)?)?;
        }
        TenantAction::Activate {
            registry,
            tenant_id,
        } => {
            print_record(&control(registry)?.activate(tenant_id)?)?;
        }
        TenantAction::RequestPurge {
            registry,
            tenant_id,
        } => {
            print_record(&control(registry)?.request_purge(tenant_id)?)?;
        }
        TenantAction::Purge {
            registry,
            tenant_id,
            confirm,
        } => {
            print_record(&control(registry)?.confirm_purge(tenant_id, confirm)?)?;
        }
        TenantAction::Status { registry } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&control(registry)?.status()?)?
            );
        }
    }
    Ok(())
}

pub(crate) fn manage_team(action: &TeamAction) -> Result<()> {
    use cortana::team::{TeamControlPlane, WorkspaceRecord};
    fn control(registry: &std::path::Path) -> Result<TeamControlPlane> {
        TeamControlPlane::open(registry)
    }
    fn print_record(record: &WorkspaceRecord) -> Result<()> {
        println!(
            "{}",
            serde_json::to_string_pretty(record)
                .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
        );
        Ok(())
    }
    match action {
        TeamAction::CreateWorkspace {
            registry,
            name,
            residency,
            store_path,
            owner_member_id,
        } => {
            let record =
                control(registry)?.create_workspace(&cortana::team::CreateWorkspaceRequest {
                    name: name.clone(),
                    residency: residency.clone(),
                    store_path: store_path.clone(),
                    owner_member_id: owner_member_id.clone(),
                })?;
            print_record(&record)?;
        }
        TeamAction::List { registry } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&control(registry)?.list()?)?
            );
        }
        TeamAction::Invite {
            registry,
            workspace_id,
            actor,
            invitee,
            role,
            ttl_seconds,
        } => {
            let invitation = control(registry)?.invite(
                workspace_id,
                actor,
                invitee,
                cortana::team::MemberRole::from(*role),
                *ttl_seconds,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&invitation)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        TeamAction::RevokeInvitation {
            registry,
            invitation_id,
            actor,
        } => {
            let revoked = control(registry)?.revoke_invitation(invitation_id, actor)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&revoked)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        TeamAction::AcceptInvitation {
            registry,
            invitation_id,
            acceptor,
        } => {
            let member = control(registry)?.accept_invitation(invitation_id, acceptor)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&member)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        TeamAction::RemoveMember {
            registry,
            workspace_id,
            actor,
            member_id,
        } => {
            let removed = control(registry)?.remove_member(workspace_id, actor, member_id)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&removed)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        TeamAction::Leave {
            registry,
            workspace_id,
            member_id,
        } => {
            let departed = control(registry)?.leave(workspace_id, member_id)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&departed)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        TeamAction::Access {
            registry,
            workspace_id,
            member_id,
        } => {
            let explanation = control(registry)?.access_explanation(workspace_id, member_id)?;
            println!("{}", serde_json::to_string_pretty(&explanation)?);
        }
        TeamAction::RequestDelete {
            registry,
            workspace_id,
            actor,
        } => {
            print_record(&control(registry)?.request_delete(workspace_id, actor)?)?;
        }
        TeamAction::Delete {
            registry,
            workspace_id,
            actor,
            confirm,
        } => {
            print_record(&control(registry)?.confirm_delete(workspace_id, actor, confirm)?)?;
        }
        TeamAction::Status { registry } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&control(registry)?.status()?)?
            );
        }
    }
    Ok(())
}
