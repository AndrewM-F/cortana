# Chat source apps

Cortana's Slack and Discord sources need an app that the operator owns. Nothing here holds a
credential. Client secrets and tokens go in private (0600) files on the machine that runs Cortana.

## Slack

1. At https://api.slack.com/apps choose Create New App, From an app manifest, pick the workspace
   and paste `slack-app-manifest.yaml`.
2. Install to Workspace. Copy the Bot User OAuth Token (`xoxb-...`) into `SLACK_BOT_TOKEN` for
   Cortana.
3. From Basic Information, write the Client ID and Client Secret to a 0600 file as
   `{"client_id":"...","client_secret":"..."}` and point the source's `oauth_client` at it.
4. In each channel to sync, run `/invite @Cortana`. Without it Slack answers `not_in_channel`.

## Discord

Discord has no manifest import. `discord-application.json` lists the settings to enter.

1. At https://discord.com/developers/applications choose New Application, named Cortana.
2. OAuth2 > Redirects: add exactly `http://127.0.0.1/callback`. The code comes back over local
   RPC, but the token exchange sends this redirect URI and Discord checks it.
3. OAuth2: copy the Client ID and reset the Client Secret. Write both to a 0600 file as
   `{"client_id":"...","client_secret":"..."}` and point the source's `oauth_client` at it. The
   secret is required.
4. Until Discord approves the app, the RPC scopes (`rpc`, `identify`, `messages.read`) work only
   for the owner and App Testers. Authorize with the owner account, or add the account under App
   Testers and accept the invite.
5. Discord Desktop must be running and signed in on the machine that runs Cortana: macOS, Linux
   (including the Flatpak and Snap packages) or Windows (named pipe `\\.\pipe\discord-ipc-N`).

## Live validation

With a scratch data directory: `cortana authorize-slack` and `cortana authorize-discord`, list
with `slack-workspaces`, `discord-servers` and `discord-channels`, add one channel each at the
Small budget with recurring sync paused, run `validate-source`, then
`sync --source <name> --require-validation`. Record one cited answer per source, a long Slack
thread chunked at message boundaries, and a Discord token refresh after a forced expiry.
