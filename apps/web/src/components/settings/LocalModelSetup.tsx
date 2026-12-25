import { errorMessage } from '../../lib/errorMessage'
import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import { ListRow } from '@adea-ai/ui/components/composites/list-row'
import { SettingsSection } from '@adea-ai/ui/components/composites/settings'
import { createToastNotice } from '@adea-ai/ui/lib/toast-notice'
import { For, Show, createSignal, onCleanup, onSettled } from 'solid-js'
import {
  getDesktopInstaller,
  invokeDesktop,
  invokeDesktopInstallerJob,
  openDesktopUrl,
} from '../../api/api'
import { cancelDesktopInstaller } from '../../api/settingsApi'
import { retryDelay } from '../../pollIntervals'
import type { DesktopInstallJob } from '../../types'
import { useSettingsConfirm } from './SettingsConfirm'

type Choice = {
  model_id: string
  quantization: string
  runtime: string
  backend: string
  license: { id: string; url: string; requires_acceptance: boolean }
}
type Stack = { embedding: Choice; reranker: Choice; download_bytes: number; ram_bytes: number }
type SetupReport = {
  catalog_digest: string
  data_directory_fingerprint: string
  hardware: { cpu: { model?: string | null }; memory: { available_bytes?: number | null } }
  stacks: Stack[]
  cpu_fallback: { stack: Stack | null }
}
type ApprovalPlan = { plan_digest: string }
type Stage = 'choices' | 'verified' | 'configured'

const megabytes = (bytes: number) => `${Math.ceil(bytes / 1024 ** 2)} MiB`
const supported = ({ embedding, reranker }: Stack) =>
  embedding.runtime === 'llama-cpp' &&
  ['cpu', 'metal'].includes(embedding.backend) &&
  reranker.runtime === 'sentence-transformers' &&
  reranker.backend === 'cpu'

/**
 * The installation this section last saw running. The desktop finishes it even when the
 * section closes, and refuses another one until then.
 */
let unfinished: DesktopInstallJob | null = null

export default function LocalModelSetup(props: {
  dirty: boolean
  onActivated: () => Promise<void>
  onOpenServices: () => void
}) {
  const confirm = useSettingsConfirm()
  const [report, setReport] = createSignal<SetupReport | null>(null)
  const [pair, setPair] = createSignal<Stack | null>(null)
  const [stage, setStage] = createSignal<Stage>('choices')
  const [busy, setBusy] = createSignal(false)
  const [message, setMessage] = createSignal('')
  const [error, setError] = createSignal('')
  createToastNotice(error, { persistent: true })
  const [job, setJob] = createSignal<DesktopInstallJob | null>(null)
  let active = false
  let alive = true
  onCleanup(() => {
    alive = false
  })

  const choices = () => {
    const data = report()
    if (!data) return []
    const stacks = data.stacks.filter(supported)
    const fallback = data.cpu_fallback.stack
    return stacks.length ? stacks : fallback && supported(fallback) ? [fallback] : []
  }

  async function run(work: () => Promise<void>, evenWhileDirty = false) {
    if (active || (props.dirty && !evenWhileDirty)) return
    active = true
    setBusy(true)
    setError('')
    setMessage('')
    try {
      await work()
    } catch (caught) {
      if (alive) {
        setMessage('')
        setError(errorMessage(caught, 'Local model setup failed.'))
      }
    } finally {
      active = false
      if (alive) {
        setBusy(false)
        setJob(null)
      }
    }
  }

  async function installer(command: string, args: Record<string, unknown>) {
    if (!alive) throw new Error('Setup closed.')
    await follow(await invokeDesktopInstallerJob(command, { ...args, approved: true }))
  }

  async function follow(started: DesktopInstallJob) {
    let current = started
    let failedReads = 0
    unfinished = current
    while (current.status === 'running' || current.status === 'cancelling') {
      if (!alive) throw new Error('Setup closed.')
      setJob(current)
      await new Promise((resolve) => setTimeout(resolve, retryDelay(500, failedReads)))
      if (!alive) throw new Error('Setup closed.')
      try {
        current = await getDesktopInstaller(current.id)
        if (failedReads) setError('')
        failedReads = 0
      } catch (caught) {
        // One failed read does not end the installation, and it can still be cancelled.
        // Only a job the desktop no longer holds has nothing left to follow.
        const failure = errorMessage(caught, 'Installation status unavailable')
        if (failure.includes('was not found')) {
          unfinished = null
          throw caught
        }
        failedReads += 1
        if (alive) setError(failure)
      }
    }
    unfinished = null
    if (!alive) throw new Error('Setup closed.')
    setJob(null)
    if (current.status !== 'succeeded') throw new Error(current.log || current.summary)
  }

  onSettled(() => {
    const left = unfinished
    if (!left) return
    void run(async () => {
      setMessage('Finishing the installation that was already running…')
      await follow(left)
      setMessage('That installation finished. Check recommended models to continue.')
    }, true)
  })

  function choose(stack: Stack | null) {
    setPair(stack)
    setStage('choices')
    setMessage('')
    setError('')
  }

  function discover() {
    return run(async () => {
      const next = await invokeDesktop<SetupReport>('desktop_model_setup_plan')
      if (!alive) return
      setReport(next)
      const fallback = next.cpu_fallback.stack
      choose(next.stacks.find(supported) ?? (fallback && supported(fallback) ? fallback : null))
    })
  }

  function install() {
    const info = report()
    const selected = pair()
    if (!info || !selected) return
    return run(async () => {
      const target = {
        catalog_digest: info.catalog_digest,
        data_directory_fingerprint: info.data_directory_fingerprint,
      }
      for (const model of [selected.embedding, selected.reranker]) {
        if (!model.license.requires_acceptance) continue
        if (
          !(await confirm(
            `Accept the ${model.license.id} license for ${model.model_id}?\n\n${model.license.url}`
          ))
        )
          return
        if (!alive) return
        await invokeDesktop('desktop_model_license_accept', {
          ...target,
          model_id: model.model_id,
          approved: true,
        })
      }
      if (
        !(await confirm(
          `Install the pinned local runtimes and download ${megabytes(selected.download_bytes)} of model files?`
        )) ||
        !alive
      )
        return
      const backend = selected.embedding.backend
      setMessage('Checking the embedding runtime…')
      const status = await invokeDesktop<{
        installation: { executable_available: boolean } | null
      }>('desktop_native_runtime_status', { backend })
      if (!status.installation?.executable_available) {
        const plan = await invokeDesktop<ApprovalPlan>('desktop_native_runtime_plan', { backend })
        await installer('desktop_native_runtime_install', {
          backend,
          accept_plan: plan.plan_digest,
        })
      }
      setMessage('Preparing the Python reranking runtime…')
      const bootstrap = await invokeDesktop<ApprovalPlan>('desktop_runtime_bootstrap_plan')
      await installer('desktop_runtime_bootstrap_install', { accept_plan: bootstrap.plan_digest })
      const environment = await invokeDesktop<ApprovalPlan>('desktop_runtime_environment_plan', {
        backend: 'cpu',
      })
      await installer('desktop_runtime_environment_install', {
        backend: 'cpu',
        accept_plan: environment.plan_digest,
      })
      for (const model of [selected.embedding, selected.reranker]) {
        setMessage(`Downloading and verifying ${model.model_id}…`)
        await installer('desktop_model_download', {
          ...target,
          model_id: model.model_id,
          quantization: model.quantization,
        })
      }
      setStage('verified')
      setMessage('Both models are verified and ready to activate.')
    })
  }

  function activate() {
    const selected = pair()
    const info = report()
    if (!selected || !info) return
    return run(async () => {
      const selection = {
        catalog_digest: info.catalog_digest,
        data_directory_fingerprint: info.data_directory_fingerprint,
        embedding_model: selected.embedding.model_id,
        embedding_quantization: selected.embedding.quantization,
        embedding_backend: selected.embedding.backend,
        reranker_model: selected.reranker.model_id,
        reranker_quantization: selected.reranker.quantization,
      }
      setMessage('Checking the installed pair and the local index…')
      const plan = await invokeDesktop<ApprovalPlan>('desktop_model_activation_plan', { selection })
      if (!alive) return
      const approved = await confirm(
        'Activate these verified local models for embedding and reranking?'
      )
      if (!alive) return
      if (!approved || props.dirty) {
        setMessage('')
        return
      }
      await invokeDesktop('desktop_model_activate', {
        selection,
        accept_plan: plan.plan_digest,
        approved: true,
      })
      if (alive) {
        setStage('configured')
        setMessage(
          'Local models are configured. Open Services to install or restart Cortana, then add your first source.'
        )
      }
      // Also after the section closed: a later save would otherwise write the
      // previous models back.
      await props.onActivated()
    })
  }

  return (
    <SettingsSection
      bodyLayout="content"
      title="Set up local models"
      description="Choose an embedding and reranking pair that fits this computer."
    >
      <div class="flex flex-wrap items-center gap-2">
        <ActionButton
          type="button"
          size="sm"
          variant="secondary"
          tooltip="Check this computer and load the signed model catalog."
          disabled={busy() || props.dirty}
          onClick={discover}
        >
          Check recommended models
        </ActionButton>
      </div>
      <p role="status" class="min-h-lh">
        {props.dirty ? 'Save or discard your settings changes before setting up models.' : ''}
      </p>
      <Show when={report()} keyed>
        {(info) => (
          <p>
            {info.hardware.cpu.model || 'CPU'}
            {info.hardware.memory.available_bytes
              ? ` · ${megabytes(info.hardware.memory.available_bytes)} available memory`
              : ''}
          </p>
        )}
      </Show>
      <p role="status" class="min-h-lh">
        {report() && choices().length === 0
          ? 'No supported local pair fits this computer and the signed catalog.'
          : ''}
      </p>
      <For each={choices()}>
        {(stack) => (
          <ListRow
            as="button"
            type="button"
            aria-pressed={pair() === stack ? 'true' : 'false'}
            disabled={busy() || props.dirty}
            tooltip="Choose this embedding and reranking pair."
            onClick={() => choose(stack)}
            description={`${stack.embedding.backend.toUpperCase()} embedding · ${megabytes(stack.download_bytes)} download · ${megabytes(stack.ram_bytes)} estimated memory`}
          >
            {`${stack.embedding.model_id} + ${stack.reranker.model_id}`}
          </ListRow>
        )}
      </For>
      <Show when={pair()} keyed>
        {(selected) => (
          <div class="flex flex-wrap items-center gap-2">
            <For
              each={[
                { model: selected.embedding, label: 'Embedding license' },
                { model: selected.reranker, label: 'Reranker license' },
              ]}
            >
              {({ model, label }) => (
                <ActionButton
                  type="button"
                  variant="outline"
                  size="xs"
                  tooltip={`Read the ${model.license.id} license for ${model.model_id}.`}
                  onClick={() =>
                    void openDesktopUrl(model.license.url).catch(() =>
                      setError('The license page could not be opened.')
                    )
                  }
                >
                  {label}
                </ActionButton>
              )}
            </For>
            <Show when={stage() === 'choices'}>
              <ActionButton
                type="button"
                size="sm"
                tooltip="Approve the runtime installation and model downloads."
                disabled={busy() || props.dirty}
                onClick={install}
              >
                Install selected pair
              </ActionButton>
            </Show>
            <Show when={stage() === 'verified'}>
              <ActionButton
                type="button"
                size="sm"
                tooltip="Verify the installed pair and review activation."
                disabled={busy() || props.dirty}
                onClick={activate}
              >
                Activate local models
              </ActionButton>
            </Show>
            <Show when={stage() === 'configured'}>
              <ActionButton
                type="button"
                size="sm"
                tooltip="Install or restart the local Cortana services."
                disabled={busy()}
                onClick={props.onOpenServices}
              >
                Open Services
              </ActionButton>
            </Show>
          </div>
        )}
      </Show>
      <Show when={job()} keyed>
        {(current) => (
          <ActionButton
            type="button"
            size="xs"
            variant="outline"
            tooltip="Cancel the current installation or model download."
            disabled={current.status === 'cancelling'}
            onClick={() =>
              void cancelDesktopInstaller(current.id).catch(() =>
                setError('The installer could not be cancelled.')
              )
            }
          >
            Cancel current job
          </ActionButton>
        )}
      </Show>
      <p role="status" class="min-h-lh">
        {message() || (busy() ? 'Checking recommended models…' : '')}
      </p>
    </SettingsSection>
  )
}
