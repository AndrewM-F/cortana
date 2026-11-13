//! Reading and compressing a chosen logo file. Only the Workspaces settings
//! upload uses it, so it loads with Settings instead of the startup chunk.

import { isWorkspaceLogoDataUrl, MAX_LOGO_BYTES } from './workspaceLogoStore'

const MAX_LOGO_DIMENSION = 1024
const COMPRESSION_QUALITIES = [0.82, 0.7, 0.58, 0.46, 0.34, 0.22, 0.1] as const
const PASSTHROUGH_LOGO_TYPES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif'])
const DECODABLE_LOGO_TYPES = new Set([
  ...PASSTHROUGH_LOGO_TYPES,
  'image/avif',
  'image/bmp',
  'image/x-ms-bmp',
  'image/tiff',
  'image/heic',
  'image/heif',
])
const LOGO_EXTENSION_TYPES: Record<string, string> = {
  avif: 'image/avif',
  bmp: 'image/bmp',
  gif: 'image/gif',
  heic: 'image/heic',
  heif: 'image/heif',
  jpeg: 'image/jpeg',
  jpg: 'image/jpeg',
  png: 'image/png',
  tif: 'image/tiff',
  tiff: 'image/tiff',
  webp: 'image/webp',
}

export function readWorkspaceLogoFile(file: File): Promise<string> {
  const declaredType = file.type.toLowerCase()
  const logoType =
    declaredType === 'image/jpg' || declaredType === 'image/pjpeg'
      ? 'image/jpeg'
      : declaredType === 'image/x-png'
        ? 'image/png'
        : declaredType ||
          LOGO_EXTENSION_TYPES[file.name.split('.').at(-1)?.toLowerCase() || ''] ||
          ''
  if (!DECODABLE_LOGO_TYPES.has(logoType)) {
    return Promise.reject(new Error('Choose an image (PNG, JPEG, WebP…).'))
  }
  const readableFile: Blob = file.type === logoType ? file : file.slice(0, file.size, logoType)
  const readAsDataUrl = (): Promise<string> =>
    new Promise((resolve, reject) => {
      const reader = new FileReader()
      reader.addEventListener(
        'error',
        () => reject(new Error('Workspace logo could not be read.')),
        { once: true }
      )
      reader.addEventListener(
        'load',
        () => {
          const value = typeof reader.result === 'string' ? reader.result : ''
          if (!isWorkspaceLogoDataUrl(value)) {
            reject(new Error('Workspace logo could not be validated.'))
            return
          }
          resolve(value)
        },
        { once: true }
      )
      reader.readAsDataURL(readableFile)
    })

  if (file.size <= MAX_LOGO_BYTES && PASSTHROUGH_LOGO_TYPES.has(logoType)) return readAsDataUrl()
  return compressWorkspaceLogo(readableFile)
}

function loadLogoImage(file: Blob): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    if (typeof Image === 'undefined') {
      reject(new Error('Workspace logo compression is not supported in this browser.'))
      return
    }
    const image = new Image()
    let objectUrl: string | null = null
    let onLoad: (() => void) | null = null
    let onError: (() => void) | null = null
    const cleanup = () => {
      if (objectUrl && typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
        URL.revokeObjectURL(objectUrl)
      }
      if (onLoad) {
        if (typeof image.removeEventListener === 'function')
          image.removeEventListener('load', onLoad)
        else {
          // oxlint-disable-next-line unicorn/prefer-add-event-listener -- compatibility with minimal test doubles
          image.onload = null
        }
      }
      if (onError) {
        if (typeof image.removeEventListener === 'function')
          image.removeEventListener('error', onError)
        else {
          // oxlint-disable-next-line unicorn/prefer-add-event-listener -- compatibility with minimal test doubles
          image.onerror = null
        }
      }
    }
    onLoad = () => {
      cleanup()
      resolve(image)
    }
    if (typeof image.addEventListener === 'function') image.addEventListener('load', onLoad)
    else {
      // oxlint-disable-next-line unicorn/prefer-add-event-listener -- compatibility with minimal test doubles
      image.onload = onLoad
    }
    const readWithFileReader = () => {
      if (objectUrl && typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
        URL.revokeObjectURL(objectUrl)
      }
      objectUrl = null
      const reader = new FileReader()
      reader.addEventListener(
        'error',
        () => {
          cleanup()
          reject(new Error('Workspace logo could not be read.'))
        },
        { once: true }
      )
      reader.addEventListener(
        'load',
        () => {
          const value = typeof reader.result === 'string' ? reader.result : ''
          if (!value) {
            cleanup()
            reject(new Error('Workspace logo could not be read.'))
            return
          }
          image.src = value
        },
        { once: true }
      )
      reader.readAsDataURL(file)
    }
    onError = () => {
      if (objectUrl) {
        readWithFileReader()
        return
      }
      cleanup()
      reject(new Error('Couldn’t read that logo. Try PNG or JPEG.'))
    }
    if (typeof image.addEventListener === 'function') image.addEventListener('error', onError)
    else {
      // oxlint-disable-next-line unicorn/prefer-add-event-listener -- compatibility with minimal test doubles
      image.onerror = onError
    }
    if (typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
      try {
        objectUrl = URL.createObjectURL(file)
        image.src = objectUrl
        return
      } catch {
        // Fall through to a data URL for browsers that reject this File.
      }
    }
    readWithFileReader()
  })
}

function canvasToBlob(canvas: HTMLCanvasElement, quality: number): Promise<Blob | null> {
  return new Promise((resolve) => canvas.toBlob(resolve, 'image/jpeg', quality))
}

async function compressWorkspaceLogo(file: Blob): Promise<string> {
  if (typeof document === 'undefined') {
    throw new Error('Workspace logo compression is not supported in this browser.')
  }
  const image = await loadLogoImage(file)
  if (!image.naturalWidth || !image.naturalHeight) {
    throw new Error('Workspace logo could not be decoded for compression.')
  }
  const canvas = document.createElement('canvas')
  const context = canvas.getContext('2d')
  if (!context) throw new Error('Workspace logo compression is not supported in this browser.')

  let width = image.naturalWidth
  let height = image.naturalHeight
  const initialScale = Math.min(1, MAX_LOGO_DIMENSION / Math.max(width, height))
  width = Math.max(1, Math.round(width * initialScale))
  height = Math.max(1, Math.round(height * initialScale))

  for (let pass = 0; pass < 8; pass += 1) {
    canvas.width = width
    canvas.height = height
    context.clearRect(0, 0, width, height)
    context.drawImage(image, 0, 0, width, height)
    for (const quality of COMPRESSION_QUALITIES) {
      const blob = await canvasToBlob(canvas, quality)
      if (!blob || blob.size > MAX_LOGO_BYTES) continue
      const value = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader()
        reader.addEventListener(
          'error',
          () => reject(new Error('Workspace logo could not be read.')),
          { once: true }
        )
        reader.addEventListener(
          'load',
          () => resolve(typeof reader.result === 'string' ? reader.result : ''),
          { once: true }
        )
        reader.readAsDataURL(blob)
      })
      if (isWorkspaceLogoDataUrl(value)) return value
    }
    if (width === 1 && height === 1) break
    width = Math.max(1, Math.round(width * 0.75))
    height = Math.max(1, Math.round(height * 0.75))
  }
  throw new Error('Workspace logo could not be compressed below 200 KB.')
}
