import { expect, test } from 'bun:test'
import { nativeArchivePin } from '../scripts/stage-native-runtime'

test('stages native CPU runtime pins for Intel Mac and Linux ARM64', () => {
  expect(nativeArchivePin('darwin', 'x64')).toMatchObject({
    name: 'llama-b12374-bin-macos-x64.tar.gz',
    size_bytes: 12_664_849,
    sha256: '78df86a6c143722bd5b3c35163f3f9685687423cd3d3caf6081bc205d9645846',
  })
  expect(nativeArchivePin('linux', 'arm64')).toMatchObject({
    name: 'llama-b12374-bin-ubuntu-arm64.tar.gz',
    size_bytes: 18_963_646,
    sha256: '40a104de1eadfce04dde5af655ce65187224751b39a894b2782eefe0d3433b69',
  })
  expect(nativeArchivePin('darwin', 'arm64').name).toBe('llama-b12374-bin-macos-arm64.tar.gz')
  expect(() => nativeArchivePin('win32', 'arm64')).toThrow('No valid pinned native CPU runtime')
})
