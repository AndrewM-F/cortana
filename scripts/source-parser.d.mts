export interface StaticRuntimeImport {
  specifier: string
  kind: 'side-effect' | 'bindings'
  bindings: Array<{ imported: string; local: string }>
}
export function parseSource(file: string, source: string): unknown
export function staticRuntimeImports(ast: unknown): StaticRuntimeImport[]
export function directRuntimeExports(ast: unknown): string[]
export function hasRuntimeDeclaration(ast: unknown, name: string): boolean
export type RuntimeReexport =
  | { kind: 'star'; source: string }
  | { kind: 'empty'; source: string }
  | { kind: 'namespace'; source?: string; exported: string }
  | { kind: 'named'; source?: string; exported: string; imported: string }
export function runtimeReexports(ast: unknown): RuntimeReexport[]
export function defaultExport(
  ast: unknown
): { kind: 'expression' } | { kind: 'identifier'; name: string } | undefined
export function dynamicRuntimeImports(
  ast: unknown,
  file: string
): Array<{ specifier: string; selection: { kind: 'all' } | { kind: 'named'; names: string[] } }>
export function selectNamespace(
  ast: unknown,
  local: string
): { kind: 'all' } | { kind: 'named'; names: string[] } | undefined
export function visitSource(node: unknown, visit: (node: unknown, parent: unknown) => void): void
