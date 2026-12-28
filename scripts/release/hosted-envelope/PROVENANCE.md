The shared control, transport, intake and wait Python modules and native age pins are
based on protected Test Suite merge 3fc9ee954abb7b2c880484183ba9dee13d110ef1 (!1194).
The vendor uses local imports, formats the wait wrapper with Cortana's Ruff settings,
and preserves Cortana's Windows CLI ZIP contract. The control and admission modules
also carry the Test Suite change that removes the dated unsigned-preview window: the
proof names the `github-unsigned-preview` route and no `previewExpiresAt`.

The protected intake and CLI also include the shared transport update from
Test Suite !1522, protected merge `b6e51d64e30399a1b67b1b73d541e0ad559e59a0`, under `shadow/hosted/`.
The only vendor adaptation is the local import namespace.

The control, intake, intake CLI and wait modules also accept one second GitHub attempt after a
lost hosted runner. This change started here and in Adea's vendored copy. Until Test Suite adopts
it, these four files differ from `shadow/hosted/`; the pins below are the local bytes. Cortana #219 also retains the original dispatch
receipt for read-only wait recovery and handles rate-limited GitHub reads.

- shadow/hosted_desktop_release.py: SHA-256 2479b537552ac8f39967d7ca1300592842f3b37aeb4316c0f2fd0fe889f35bd3
- shadow/hosted_release_admission.py: SHA-256 e986e2a3f9302b52a6b4b208071e0ddb8ba627c150739dfbaab0b6aedc582000
- shadow/hosted_release_envelope.py: SHA-256 51c79a8a639c2c4bc0251e74bafcb2fdfb250c00a7c69dfeeffdd3bbb4d05fcd
- shadow/hosted_release_intake.py: SHA-256 8bb4bc7cda8beed79bc00f7bbe06513452422198909272bedff1fe383aab1fff
- shadow/hosted_release_intake_cli.py: SHA-256 d6fd3c18bcb8ee2f3b235bc9874c23197283280ec9c5e0c02275aa847eaaeecc
- shadow/hosted_release_wait_cli.py: SHA-256 5780dbdfb3eb918c43d9c01cdef724983a82ee72c98436ba1225c9f7b18b2921
- qualification/fleet/hosted-release-age.json: SHA-256 a14354df43a877b160ddd759d9c8085ffc812d35abcbb4133475d8caab05343e

The public runner reads the public recipient from exact GitLab job evidence. It
does not receive a decryption identity, signing keys, a GitLab API token or any
publishing credentials. Protected GitLab jobs perform dispatch, intake and
publication; the private intake files are never uploaded as GitLab artifacts.

Intel-only input verifier: byte-identical to Test Suite !1100 protected merge
`9012104d038158e1e1194a3bc3d6b2472b613d90`, path
`shadow/verify_intel_voice_capsule.py`, SHA-256
`3c78ff8e20d96bea983ab39c1fa1469a3c07e7e5a725b277f6c2422c03e19496`.
The GitHub Intel job downloads only the digest-pinned Voice archive from the existing adea.dev Voice channel. Desktop build outputs are not uploaded there.
It uses no app, repository or environment credentials; the extracted bytes stay in
the job's private build directory. This does not change installer handoff encryption.
