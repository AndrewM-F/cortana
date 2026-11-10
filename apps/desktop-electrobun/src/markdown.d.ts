/** The host imports CHANGELOG.md as text for the update dialog. */
declare module '*.md' {
  const text: string
  export default text
}
