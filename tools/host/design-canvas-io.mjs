import { access, mkdir, stat, writeFile } from 'node:fs/promises'
import { hostNative, readHostBytes, runHostOperation } from './operation-effect.mjs'

/** @param {string} path @param {AbortSignal} [signal] */
export const canvasRead = (path, signal) =>
  runHostOperation(
    hostNative((inner) => readHostBytes(path, inner)),
    { signal }
  )
/** @param {string} path @param {AbortSignal} [signal] */
export const canvasExists = (path, signal) =>
  runHostOperation(
    hostNative(() =>
      access(path).then(
        () => true,
        () => false
      )
    ),
    { signal }
  )
/** @param {string} path @param {AbortSignal} [signal] */
export const canvasStat = (path, signal) =>
  runHostOperation(
    hostNative(() => stat(path)),
    { signal }
  )
/** @param {string} path @param {AbortSignal} [signal] */
export const canvasMkdir = (path, signal) =>
  runHostOperation(
    hostNative(() => mkdir(path, { recursive: true })),
    { signal }
  )
/** @param {string} path @param {string} value @param {AbortSignal} [signal] */
export const canvasWrite = (path, value, signal) =>
  runHostOperation(
    hostNative(() => writeFile(path, value)),
    { signal }
  )
