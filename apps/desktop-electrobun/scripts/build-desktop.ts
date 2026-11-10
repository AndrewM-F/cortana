import {
  parseDesktopBuildEnvironment,
  runElectrobunBuild,
} from '@adea-ai/app-framework/desktop-build'
import { appConfig } from '../src/app-config'

// scripts/stage.ts stages the update helper and the bundle inputs electrobun.config.ts copies.
const environment = parseDesktopBuildEnvironment(process.argv.slice(2))
await runElectrobunBuild({ environment, appName: appConfig.name })
