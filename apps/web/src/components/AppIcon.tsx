export function AppIcon(props: { size?: number }) {
  const size = () => props.size ?? 16
  return <img src="/app-icon.svg" alt="" width={size()} height={size()} aria-hidden="true" />
}
