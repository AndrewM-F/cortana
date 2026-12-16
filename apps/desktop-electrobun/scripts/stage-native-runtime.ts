import { stageNativeRuntime as stageNativeRuntimeHost } from '../../../tools/host/stage-native-runtime.mjs'
import registry from '../../../packaging/runtimes/registry-v1.json'

type ArchivePin = { name: string; url: string; size_bytes: number; sha256: string }

const hostTargets: Record<string, string> = {
  'darwin/arm64': 'macos-aarch64',
  'darwin/x64': 'macos-x86_64',
  'linux/arm64': 'linux-aarch64',
  'linux/x64': 'linux-x86_64',
  'win32/x64': 'windows-x86_64',
}
export function nativeArchivePin(platform: string, architecture: string): ArchivePin {
  const target = hostTargets[`${platform}/${architecture}`]
  const cpu = registry.packages.find((entry) => entry.id === `llama.cpp-${target}-cpu`)
  const pin = cpu?.archives.at(0)
  if (
    !target ||
    !cpu?.installable ||
    cpu.publisher !== 'ggml-org/llama.cpp' ||
    !/^b[0-9]+$/.test(cpu.version) ||
    cpu.archives.length !== 1 ||
    !pin ||
    !/^llama-[a-z0-9._-]+\.(?:tar\.gz|zip)$/.test(pin.name) ||
    pin.url !==
      `https://github.com/ggml-org/llama.cpp/releases/download/${cpu.version}/${pin.name}` ||
    !Number.isSafeInteger(pin.size_bytes) ||
    pin.size_bytes < 1 ||
    pin.size_bytes > 512 * 1024 * 1024 ||
    !/^[a-f\d]{64}$/.test(pin.sha256)
  ) {
    throw new Error('No valid pinned native CPU runtime for this desktop target')
  }
  if (platform === 'darwin' && architecture === 'arm64') {
    const metal = registry.packages.find((entry) => entry.id === `llama.cpp-${target}-metal`)
    if (!metal?.installable || JSON.stringify(metal.archives) !== JSON.stringify(cpu.archives))
      throw new Error('Apple Silicon CPU and Metal runtime archive pins differ')
  }
  return pin
}

export function stageNativeRuntime(output: string, options: { signal?: AbortSignal } = {}) {
  return stageNativeRuntimeHost(output, nativeArchivePin(process.platform, process.arch), options)
}
