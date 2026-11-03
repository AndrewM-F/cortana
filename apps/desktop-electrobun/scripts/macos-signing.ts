/**
 * The macOS signing identity for a build. Electrobun signs the whole stable payload (every
 * nested Mach-O, then the bundle seal) only when it is given an identity. A release build
 * with no Developer ID configured uses `-`, an ad-hoc seal, so the app never ships with a
 * mix of signatures or without a bundle seal. An explicitly configured identity is kept.
 */
export function macosSigningEnv(
  env: NodeJS.ProcessEnv,
  platform: NodeJS.Platform,
  environment: string
): NodeJS.ProcessEnv {
  if (platform !== 'darwin' || environment !== 'stable' || env.ELECTROBUN_DEVELOPER_ID?.trim())
    return env
  return { ...env, ELECTROBUN_DEVELOPER_ID: '-' }
}

/** Whether electrobun.config.ts asks Electrobun to sign: only when an identity is configured. */
export const signsMacosBuild = (env: NodeJS.ProcessEnv): boolean =>
  Boolean(env.ELECTROBUN_DEVELOPER_ID?.trim())
