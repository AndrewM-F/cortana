/** What a caught failure says, or `fallback` when it is not an error with a message. */
export function errorMessage(caught: unknown, fallback: string): string {
  return caught instanceof Error ? caught.message : fallback
}
