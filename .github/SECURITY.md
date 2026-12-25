# Security Policy

## Reporting a vulnerability

**Do not open a public issue or merge request for a vulnerability report.**
Email [security@adea.dev](mailto:security@adea.dev) with `SECURITY` in the subject line
and name the affected project. Do not include credentials, tokens, database
URLs, customer data, or other secrets; describe the type and location instead.

If you cannot access the affected project, email is still the right reporting
channel. We will coordinate any follow-up privately.

## What to include

- The project and, if relevant, whether it was the cloud service or a local
  install.
- Version, commit SHA, or release tag.
- What an attacker gains and what access they need to start.
- Steps to reproduce or a proof of concept that contains no live secrets.
- The impact you believe it has and how you would prioritize it.

## What to expect

- An acknowledgement within **3 business days**.
- An assessment with a severity and a decision within **14 days**.
- A fix, or a mitigation and a published advisory, on a timeline we agree with
  you. We will not publish anything that names you without your say-so.
- Credit in the advisory unless you would rather we did not.

We will coordinate disclosure with you rather than announcing a fix on a date we
pick unilaterally. If a report is not a vulnerability, we will say so plainly
and tell you what we think it is instead.

## Scope

In scope are repositories in the [ADEA GitLab group](https://gitlab.com/adea-ai)
that you are authorized to access, including private projects.

Especially interested in:

- **Cortana authorization.** Source authorization, ingestion, model use, and
  memory writes are separate explicit decisions. A way to bypass one is a
  serious finding.
- **Control Plane credential handling.** Credential storage, key registration,
  and remote-control authentication.
- **Relay and sync encryption.** The cloud relays and syncs ciphertext only.
  Any way for it to see plaintext content or provider keys is serious.
- **Build and integration secrets.** Credential exposure in pipelines,
  integrations, or local release tooling.
