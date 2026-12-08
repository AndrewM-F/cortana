The shared control, transport, intake Python modules and native age pins are
based on protected Test Suite merge f58251afb36bfb4f0a1919dbecd2f59ecd53ada8 (!1101).
The hosted control differs only by the approved December 8 preview expiry extension:

- shadow/hosted_desktop_release.py: SHA-256 3d6493f23483d4a04fcd2873328017d6b90875519cb711b4057324b9fe739037
- shadow/hosted_release_admission.py: SHA-256 9a89984da765bdf5c1f4c695d9ecb108e4f2f2f68c049c13d6f92bea3fb041eb
- shadow/hosted_release_envelope.py: SHA-256 51c79a8a639c2c4bc0251e74bafcb2fdfb250c00a7c69dfeeffdd3bbb4d05fcd
- shadow/hosted_release_intake.py: SHA-256 99738721c73418479f1c7a065e2449aabe47a0f5214ad98593bf672ad3e489cb
- shadow/hosted_release_intake_cli.py: SHA-256 ce0af927ec2ad34e7c100bd677d26e8c0264d03ea925bcad4ef6e722dce4e82a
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
