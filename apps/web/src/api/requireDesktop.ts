/** Refuses a call that only the desktop app can answer: "Audit is available in Cortana Desktop". */
export function requireDesktop(isDesktopApp: boolean, subject: string): void {
  if (!isDesktopApp) throw new Error(`${subject} available in Cortana Desktop`)
}
