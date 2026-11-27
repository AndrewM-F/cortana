# Offline Cortana package-channel planning fixture

This is not product policy. The shared `@adea-ai/app-framework-release-tools` 0.10.0
planner renders metadata locally from synthetic manifests. No CircleCI job references
this fixture. It does not change Cortana's active Arch repository, first-activation
policy, update feed, or any published configuration.

Run with an already available, verified 0.10.0 CLI:

```sh
bash apps/desktop-electrobun/tests/fixtures/package-channels/verify.sh /path/to/adea-release
```

The Cortana app ID and Mac/Windows archive templates match the protected app config.
The Debian filename is a fixture for the naming shape, not qualification of a production
APT package. The tap, WinGet package ID/publisher/nested executable, APT repo/key,
and resulting artifact URLs are test identities, not enrollment or supported
installer commands. The fixture uses no real artifact, signing key, registry
publication, installed system package, or native test environment. Stable
`catalogEligible` is the planner's shape selection, not authorization to publish.
