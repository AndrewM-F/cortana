/** Format elapsed or budget seconds consistently across source telemetry. */
export function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds}s`
  const minutes = Math.floor(seconds / 60)
  const remainingSeconds = seconds % 60
  if (minutes < 60)
    return remainingSeconds === 0 ? `${minutes}m` : `${minutes}m ${remainingSeconds}s`
  const hours = Math.floor(minutes / 60)
  const remainingMinutes = minutes % 60
  return [
    `${hours}h`,
    remainingMinutes === 0 ? '' : `${remainingMinutes}m`,
    remainingSeconds === 0 ? '' : `${remainingSeconds}s`,
  ]
    .filter(Boolean)
    .join(' ')
}
