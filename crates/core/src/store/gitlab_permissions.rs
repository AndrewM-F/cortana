use super::*;
use crate::{
    auth::Principal,
    config::{Config, GITLAB_ACL_PREFIX, GitLabProjectBinding},
};
use chrono::NaiveDate;

const MAX_MEMBERS: usize = 10_000;
const SNAPSHOT_SECONDS: i64 = 3_600;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabMembershipSnapshot {
    issuer: String,
    project_id: i64,
    visibility: String,
    members: Vec<GitLabMember>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GitLabMember {
    user_id: i64,
    expires_at: Option<NaiveDate>,
}

/// A newer refresh invalidates a previous attempt, including a concurrent one.
pub struct GitLabPermissionRefresh {
    binding: GitLabProjectBinding,
    attempt: String,
    started: i64,
}

impl Store {
    /// Refuse to serve a protected source alias that still contains documents
    /// indexed under a previous ACL configuration.
    pub fn validate_gitlab_sources(&self, config: &Config) -> Result<()> {
        if config.gitlab_projects.is_empty() {
            return Ok(());
        }
        let reader = self.reader();
        let unmanaged: bool = reader.query_row(
            "SELECT EXISTS(SELECT 1 FROM documents
             WHERE (source IN ('gitlab','gitlab-activity')
                    OR json_extract(metadata_json,'$.connector_kind') IN ('gitlab','gitlab-activity'))
               AND (json_array_length(acl_json)<>1
                    OR coalesce(substr(json_extract(acl_json,'$[0]'),1,length(?1)),'')<>?1))",
            [GITLAB_ACL_PREFIX],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !unmanaged,
            "the team store contains GitLab evidence without a membership ACL; use a fresh team store"
        );
        let mut query = reader.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM documents WHERE project=?1 AND source=?2 AND acl_json<>?3)",
        )?;
        for source in &config.sources {
            let Some(binding) = config.gitlab_projects.get(&source.name) else {
                continue;
            };
            let expected = serde_json::to_string(&[binding.acl()])?;
            let mismatched: bool = query.query_row(
                params![
                    source.project,
                    source.source.as_deref().unwrap_or(&source.name),
                    expected
                ],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                !mismatched,
                "GitLab source {} has previously indexed evidence with a different ACL; use a fresh team store",
                source.name
            );
        }
        Ok(())
    }

    pub fn begin_gitlab_permission_refresh(
        &self,
        binding: &GitLabProjectBinding,
    ) -> Result<GitLabPermissionRefresh> {
        let acl = binding.acl();
        let attempt = uuid::Uuid::new_v4().to_string();
        let started = Utc::now().timestamp();
        let mut writer = self.writer();
        let transaction = writer.transaction()?;
        transaction.execute(
            "INSERT INTO gitlab_permission_snapshots(acl, issuer, attempt) VALUES(?1,?2,?3)
             ON CONFLICT(acl) DO UPDATE SET attempt=excluded.attempt, expires_at=NULL, visibility=NULL",
            params![acl, binding.issuer, attempt],
        )?;
        transaction.execute("DELETE FROM gitlab_permission_members WHERE acl=?1", [&acl])?;
        transaction.commit()?;
        Ok(GitLabPermissionRefresh {
            binding: binding.clone(),
            attempt,
            started,
        })
    }

    pub fn install_gitlab_membership(
        &self,
        refresh: GitLabPermissionRefresh,
        snapshot: GitLabMembershipSnapshot,
    ) -> Result<()> {
        let now = Utc::now();
        let expires_at = refresh.started.saturating_add(SNAPSHOT_SECONDS);
        anyhow::ensure!(
            snapshot.issuer == refresh.binding.issuer
                && snapshot.project_id == refresh.binding.project_id
                && matches!(
                    snapshot.visibility.as_str(),
                    "private" | "internal" | "public"
                )
                && snapshot.members.len() <= MAX_MEMBERS
                && now.timestamp() < expires_at,
            "GitLab membership does not match the registered project or refresh bounds"
        );
        let mut seen = HashSet::new();
        anyhow::ensure!(
            snapshot
                .members
                .iter()
                .all(|member| member.user_id > 0 && seen.insert(member.user_id)),
            "GitLab membership contains invalid or duplicate IDs"
        );
        let acl = refresh.binding.acl();
        let mut writer = self.writer();
        let transaction = writer.transaction()?;
        let updated = transaction.execute(
            "UPDATE gitlab_permission_snapshots SET expires_at=?1, visibility=?2
             WHERE acl=?3 AND attempt=?4 AND expires_at IS NULL",
            params![expires_at, snapshot.visibility, acl, refresh.attempt],
        )?;
        anyhow::ensure!(updated == 1, "GitLab membership refresh was superseded");
        {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO gitlab_permission_members(acl, user_id, expires_at) VALUES(?1,?2,?3)",
            )?;
            for member in snapshot.members {
                let expiration = member
                    .expires_at
                    .and_then(|date| date.and_hms_opt(0, 0, 0))
                    .map(|instant| instant.and_utc().timestamp());
                insert.execute(params![acl, member.user_id, expiration])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Enrich fresh authentication results with current project grants.
    /// Unavailable membership storage leaves the principal without project grants.
    pub fn apply_gitlab_membership(&self, principal: &mut Principal) {
        principal.clear_gitlab_projects();
        let Some(identity) = principal.gitlab_identity() else {
            return;
        };
        let result = (|| -> Result<Vec<String>> {
            let reader = self.reader();
            let mut query = reader.prepare_cached(
                "SELECT member.acl FROM gitlab_permission_members AS member
                 JOIN gitlab_permission_snapshots AS snapshot ON snapshot.acl=member.acl
                 WHERE member.user_id=?1 AND snapshot.issuer=?2 AND snapshot.expires_at>?3
                   AND (member.expires_at IS NULL OR member.expires_at>?3)",
            )?;
            let grants = query
                .query_map(
                    params![identity.user_id, identity.issuer, Utc::now().timestamp()],
                    |row| row.get(0),
                )?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(grants)
        })();
        match result {
            Ok(grants) => principal.grant_gitlab_projects(grants),
            Err(error) => tracing::warn!(%error, "could not load current GitLab project grants"),
        }
    }
}
