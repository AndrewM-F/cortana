import { access, mkdir, stat, writeFile } from 'node:fs/promises'
import { hostNative, readHostBytes, runHostOperation } from './operation-effect.ts'

export const canvasRead = (path: string, signal?: AbortSignal) =>
  runHostOperation(
    hostNative((inner) => readHostBytes(path, inner)),
    { signal }
  )
export const canvasExists = (path: string, signal?: AbortSignal) =>
  runHostOperation(
    hostNative(() =>
      access(path).then(
        () => true,
        () => false
      )
    ),
    { signal }
  )
export const canvasStat = (path: string, signal?: AbortSignal) =>
  runHostOperation(
    hostNative(() => stat(path)),
    { signal }
  )
export const canvasMkdir = (path: string, signal?: AbortSignal) =>
  runHostOperation(
    hostNative(() => mkdir(path, { recursive: true })),
    { signal }
  )
export const canvasWrite = (path: string, value: string, signal?: AbortSignal) =>
  runHostOperation(
    hostNative(() => writeFile(path, value)),
    { signal }
  )
