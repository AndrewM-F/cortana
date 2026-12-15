#!/usr/bin/env node

import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  prepareResources,
  prepareBundledResources,
} from '../../tools/host/prepare-desktop-resources.mjs'

export {
  prepareResources,
  prepareBundledResources,
} from '../../tools/host/prepare-desktop-resources.mjs'

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2)
  if (args.length === 1 && args[0] === '--with-python-bootstrap') await prepareBundledResources()
  else if (args.length === 0) prepareResources()
  else throw new Error('Unknown resource preparation arguments')
}
