// The guided setup UI runs against this fixture only in the opt-in demo server.
const paired = (backend) => ({
  embedding: {
    model_id: 'Qwen/Qwen3-Embedding-0.6B-GGUF',
    runtime: 'llama-cpp',
    backend,
    quantization: 'Q8_0',
    license: {
      id: 'Apache-2.0',
      url: 'https://example.test/embedding-license',
      requires_acceptance: false,
    },
  },
  reranker: {
    model_id: 'cross-encoder/ettin-reranker-32m-v1',
    runtime: 'sentence-transformers',
    backend: 'cpu',
    quantization: 'fp32',
    license: {
      id: 'Apache-2.0',
      url: 'https://example.test/reranker-license',
      requires_acceptance: false,
    },
  },
  download_bytes: 823 * 1024 ** 2,
  ram_bytes: 2048 * 1024 ** 2,
})

export function createLocalModelFixture(scenario) {
  const succeeded = { id: 'fixture-model-job', status: 'succeeded' }
  let cancelled = false
  return async (command, args) => {
    switch (command) {
      case 'desktop_model_setup_plan':
        return {
          catalog_digest: 'synthetic-catalog',
          data_directory_fingerprint: 'synthetic-location',
          hardware: {
            cpu: { model: 'Apple Silicon' },
            memory: { available_bytes: 8192 * 1024 ** 2 },
          },
          stacks: [paired('metal'), paired('cpu')],
          cpu_fallback: { stack: paired('cpu') },
        }
      case 'desktop_native_runtime_status':
        return { installation: { executable_available: true } }
      case 'desktop_runtime_bootstrap_plan':
      case 'desktop_runtime_environment_plan':
        return { plan_digest: 'synthetic-plan' }
      case 'desktop_runtime_bootstrap_install':
      case 'desktop_runtime_environment_install':
        return succeeded
      case 'desktop_model_download':
        if (args?.model_id?.startsWith('Qwen/') && scenario === 'embedding-guided-cancel')
          return { ...succeeded, status: 'running' }
        return succeeded
      case 'desktop_installer_cancel':
        cancelled = true
        return { ...succeeded, status: 'cancelling' }
      case 'desktop_installer_status':
        return cancelled
          ? { ...succeeded, status: 'cancelled', log: 'Model download cancelled.' }
          : { ...succeeded, status: 'running' }
      case 'desktop_model_activation_plan':
        if (scenario === 'embedding-guided-conflict')
          throw new Error(
            'The selected embedding model conflicts with this index. Choose a fresh data directory or review a generation migration.'
          )
        return { plan_digest: 'synthetic-activation' }
      case 'desktop_model_activate':
        return {}
      default:
        throw new Error(`Unexpected model fixture command: ${command}`)
    }
  }
}
