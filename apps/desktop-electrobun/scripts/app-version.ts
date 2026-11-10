import { applicationVersion as releaseVersion } from '@adea-ai/app-framework/release-version'
import { appConfig } from '../src/app-config'

/** Keep the shell and its client on the same validated release version. */
export function applicationVersion(env: Record<string, string | undefined> = process.env): string {
  return releaseVersion(env, appConfig.version)
}
