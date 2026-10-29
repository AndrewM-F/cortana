import { appConfig } from '../src/app-config'

/** Keep the shell and its client on the same validated release version. */
export function applicationVersion(env: Record<string, string | undefined> = process.env): string {
  const version = env.ADEA_APP_RELEASE_VERSION ?? appConfig.version
  if (version.length > 64 || !/^\d+\.\d+\.\d+(?:-dev\.\d+)?$/.test(version))
    throw new Error('Invalid application release version')
  return version
}
