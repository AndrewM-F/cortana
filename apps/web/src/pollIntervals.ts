/**
 * How often the app polls native desktop work while it is active. Each poll reads its interval
 * when it starts, so full-app tests can shorten these instead of waiting out real seconds.
 */
export const pollIntervals = {
  /** The shell's poll of active source jobs. */
  sourceJobMs: 1_000,
  /** The shell's poll of an active installer job. */
  installerMs: 1_000,
  /** The shell's poll of a downloading or installing update. */
  updateProgressMs: 400,
  /** The update dialog's poll while native work runs (the dialog clamps it to 250 ms or more). */
  updateDialogMs: 500,
  /** Settings' own source-job poll when no shell source jobs are passed in. */
  standaloneSourceJobMs: 700,
  /** Settings' own installer poll when no shell installer job is passed in. */
  standaloneInstallerMs: 700,
}

/** The wait before the next status read: doubled for each failed read in a row, 10 s at most. */
export const retryDelay = (ms: number, failures: number) => Math.min(ms * 2 ** failures, 10_000)
