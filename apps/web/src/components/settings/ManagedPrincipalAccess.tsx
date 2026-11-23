import { For, Show, createSignal, onSettled } from 'solid-js'
import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import { Alert, AlertDescription } from '@adea-ai/ui/components/ui/alert'
import { Card, CardContent, CardHeader, CardTitle } from '@adea-ai/ui/components/ui/card'
import { FieldGroup, FieldLegend, FieldSet, FormField } from '@adea-ai/ui/components/ui/field'
import { Checkbox } from '@adea-ai/ui/components/ui/checkbox'
import { Input } from '@adea-ai/ui/components/ui/input'
import {
  editManagedPrincipal,
  getManagedPrincipals,
  type ManagedPrincipal,
  type ManagedPrincipalEdit,
} from '../../api/settingsApi'
import { useSettingsConfirm } from './SettingsConfirm'

export function ManagedPrincipalAccess() {
  const confirm = useSettingsConfirm()
  const [principals, setPrincipals] = createSignal<ManagedPrincipal[]>([])
  const [principal, setPrincipal] = createSignal('')
  const [acl, setAcl] = createSignal('')
  const [scopes, setScopes] = createSignal(['query', 'status'])
  const [token, setToken] = createSignal('')
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal('')

  async function refresh() {
    setError('')
    try {
      setPrincipals(await getManagedPrincipals())
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : 'Managed principals could not be loaded.')
    }
  }
  onSettled(() => {
    void refresh()
  })

  async function apply(edit: ManagedPrincipalEdit) {
    if (busy()) return
    setBusy(true)
    try {
      const message =
        edit.action === 'mint'
          ? `Issue a token for ${edit.principal} with ${edit.scopes.join(', ')} access?`
          : edit.action === 'rotate'
            ? `Rotate the token for ${edit.principal}? The previous token stops working immediately.`
            : `Revoke the token for ${edit.principal} immediately?`
      if (!(await confirm(message, { destructive: edit.action !== 'mint' }))) return
      setToken('')
      setError('')
      const receipt = await editManagedPrincipal(edit)
      setToken(receipt.token ?? '')
      if (edit.action === 'mint') setPrincipal('')
      await refresh()
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : 'The principal could not be changed.')
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle>Managed agent tokens</CardTitle>
      </CardHeader>
      <CardContent>
        <FieldGroup columns={2}>
          <FormField label="Managed principal name">
            <Input
              value={principal()}
              maxlength={64}
              onInput={(event) => setPrincipal(event.currentTarget.value)}
            />
          </FormField>
          <FormField label="Managed ACL labels" hint="Comma-separated workspace labels">
            <Input value={acl()} onInput={(event) => setAcl(event.currentTarget.value)} />
          </FormField>
        </FieldGroup>
        <FieldSet>
          <FieldLegend>Managed token scopes</FieldLegend>
          <div class="flex flex-wrap gap-3">
            <For each={['query', 'status', 'memory']}>
              {(scope) => (
                <Checkbox
                  label={scope}
                  checked={scopes().includes(scope)}
                  onChange={(checked: boolean) =>
                    setScopes((current) =>
                      checked ? [...current, scope] : current.filter((entry) => entry !== scope)
                    )
                  }
                />
              )}
            </For>
          </div>
        </FieldSet>
        <div class="flex flex-wrap gap-2">
          <ActionButton
            type="button"
            size="sm"
            tooltip="Review and issue a token for this principal."
            disabled={busy() || !principal().trim() || scopes().length === 0}
            onClick={() =>
              void apply({
                action: 'mint',
                principal: principal().trim(),
                scopes: scopes(),
                acl: acl()
                  .split(',')
                  .map((label) => label.trim())
                  .filter(Boolean),
              })
            }
          >
            Issue token
          </ActionButton>
          <ActionButton
            type="button"
            size="sm"
            variant="outline"
            tooltip="Reload managed principals."
            disabled={busy()}
            onClick={() => void refresh()}
          >
            Refresh managed tokens
          </ActionButton>
        </div>
        <Show when={error()}>
          <Alert variant="destructive" role="alert">
            <AlertDescription>{error()}</AlertDescription>
          </Alert>
        </Show>
        <Show when={token()}>
          <FormField label="New managed token" hint="Copy this token before dismissing it.">
            <Input value={token()} readonly autocomplete="off" spellcheck={false} />
          </FormField>
          <ActionButton
            type="button"
            size="sm"
            variant="outline"
            tooltip="Remove the issued token from this view."
            onClick={() => setToken('')}
          >
            Dismiss token
          </ActionButton>
        </Show>
        <For each={principals()}>
          {(entry) => (
            <div class="flex flex-wrap items-center gap-2">
              <span>{entry.principal}</span>
              <Show when={entry.active} fallback={<span>Revoked</span>}>
                <ActionButton
                  type="button"
                  size="sm"
                  variant="outline"
                  tooltip={`Replace the token for ${entry.principal}.`}
                  disabled={busy()}
                  onClick={() => void apply({ action: 'rotate', principal: entry.principal })}
                >
                  Rotate {entry.principal}
                </ActionButton>
                <ActionButton
                  type="button"
                  size="sm"
                  variant="destructive"
                  tooltip={`Revoke the token for ${entry.principal}.`}
                  disabled={busy()}
                  onClick={() => void apply({ action: 'revoke', principal: entry.principal })}
                >
                  Revoke {entry.principal}
                </ActionButton>
              </Show>
            </div>
          )}
        </For>
      </CardContent>
    </Card>
  )
}
