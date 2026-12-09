# Cortana project skills

Coding-agent skills shared by Cortana contributors and automation, kept as plain files so a checkout
is self-contained. `.skill-lock.json` records where each came from; `ui-sdk` is recorded in the root
`skills-lock.json` because it is installed with `npx skills add vercel-labs/ui --skill ui-sdk`.

- `accessibility`, `frontend-ui-engineering`: the desktop and web UI.
- `shadcn`: reading shared components. Take them from `@adea-ai/ui`; do not generate them here.
- `ui-sdk`: the behaviour primitives under `@adea-ai/ui` (see `AGENTS.md`).
- `performance-optimization`: measured retrieval, ingestion and UI work.
- `security-and-hardening`: connectors, auth, access rules and personal data.
- `test-driven-development`, `incremental-implementation`, `verification-before-completion`: safe
  changes.
- `code-review`, `code-simplification`, `typescript-advanced-types`: review and the TypeScript UI.

Review a skill refresh like any other change, and keep local adaptations.
