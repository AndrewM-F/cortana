import { Kbd } from '@adea-ai/ui/components/ui/kbd'
import { Spinner } from '@adea-ai/ui/components/ui/spinner'
import {
  createContext,
  createSignal,
  For,
  lazy,
  Loading,
  mapArray,
  onCleanup,
  Show,
  useContext,
} from 'solid-js'
import { type JSX } from '@solidjs/web'

import { createMediaQuery, DEFAULT_NARROW_QUERY } from '@adea-ai/app-framework/app-utilities'
import {
  ArrowLeft,
  ArrowRight,
  BookOpenText,
  CircleHelp,
  Database,
  GitFork,
  Inbox,
  Info,
  Megaphone,
  MessageCircle,
  MoreVertical,
  RefreshCw,
  Search,
  Settings2,
  Sparkles,
  TerminalSquare,
} from '@lucide/solid'

import { Badge } from '@adea-ai/ui/components/ui/badge'
import { EntityIcon } from '@adea-ai/ui/components/ui/entity-icon'
import { AccountMenu, createAppMenuItems } from '@adea-ai/ui/components/composites/account-menu'
import type { AccountMenuItem } from '@adea-ai/ui/components/composites/account-menu'
import { ActionButton as Button } from '@adea-ai/ui/components/composites/action-button'
import {
  SideRail,
  SideRailContent,
  SideRailFooter,
  SideRailHeader,
  SideRailItem,
  SideRailSection,
} from '@adea-ai/ui/components/layout/side-rail'
import {
  StatusBar as SharedStatusBar,
  StatusBarSpacer,
} from '@adea-ai/ui/components/layout/status-bar'
import {
  Popover,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
} from '@adea-ai/ui/components/ui/popover'
import { Activity } from '@lucide/solid'
import { WorkspaceSwitcher } from '@adea-ai/ui/components/composites/workspace-switcher'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbList,
  BreadcrumbPage,
} from '@adea-ai/ui/components/ui/breadcrumb'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from '@adea-ai/ui/components/ui/dropdown-menu'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@adea-ai/ui/components/ui/input-group'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@adea-ai/ui/components/ui/sheet'
import { isDesktopApp } from '@/api/api'
import { ApplicationShell as FrameworkApplicationShell } from '@adea-ai/app-framework/app-shell'
import { shortcutLabel } from '@/shortcuts'
import { systemStatusAnchorRect } from '@/components/shell/systemStatusAnchor'
import { WorkspaceLogo } from '@/workspaceLogos'

type WorkspaceOption = { id: string; name: string; color: string | null }

type CortanaNavigationValue = {
  /** Whether the Sources sidebar is open at wide widths. */
  sidebarOpen: () => boolean
  setSidebarOpen: (open: boolean) => void
  isMobile: () => boolean
}

// A null default keeps this hook's own error: Solid 2 throws its generic
// ContextNotFoundError for a default-less context read outside a provider.
const CortanaNavigationContext = createContext<CortanaNavigationValue | null>(null)

function useCortanaNavigation() {
  const value = useContext(CortanaNavigationContext)
  if (!value) throw new Error('Cortana navigation must be used within ShellProvider.')
  return value
}

export type AppView = 'knowledge' | 'settings' | 'inbox' | 'conversations' | 'agent-tools' | 'index'

export type NavigationProps = {
  view: AppView
  workspaceTab?: 'answer' | 'document' | 'sources' | 'graph' | 'timeline'
  onNavigate: (view: AppView) => void
  onOpenGraph: () => void
  /** Opens About after the utilities menu closes, returning focus to its trigger. */
  onOpenAbout?: (opener?: HTMLButtonElement) => void
  /** Opens the Help Center dialog after the utilities menu closes. */
  onOpenHelp?: (opener?: HTMLButtonElement) => void
  /** Opens the prefilled product feedback form. */
  onOpenFeedback?: (opener?: HTMLButtonElement) => void
  /** Opens the shared updater dialog. */
  onOpenUpdates?: (opener?: HTMLButtonElement) => void
  /** Moves focus to the knowledge search, the rail's search entry point. */
  onSearch?: () => void
}

export type HeaderProps = {
  query: string
  loading: boolean
  searchRef: { current: HTMLInputElement | null }
  /** The menu trigger that holds the search box; the focus fallback while the menu is closed. */
  searchTriggerRef: { current: HTMLElement | null }
  /** Whether the top bar's search menu (search box and Reflect) is open. */
  searchOpen: boolean
  onSearchOpenChange: (open: boolean) => void
  canGoBack: boolean
  canGoForward: boolean
  onQueryChange: (value: string) => void
  /**
   * Submits the search. `query` is the text to search when it is known ahead of the `query` prop
   * (a final dictation result), since the prop's signal write may not have settled yet.
   */
  onSubmit: (event: SubmitEvent, query?: string) => void
  onReflect: () => void
  onHistoryBack: () => void
  onHistoryForward: () => void
  onOpenSources: (origin?: HTMLElement | null) => void
  onOpenFilters: () => void
  onOpenHistory: () => void
  onOpenContext: (origin?: HTMLElement | null) => void
  onOpenCommands: (origin?: HTMLElement | null) => void
  /** The workspace list behind the title bar's workspace switcher. */
  workspaces?: WorkspaceOption[]
  workspace?: string
  onWorkspaceChange?: (workspace: string) => void
  /** Opens the Workspaces settings, offered from the switcher's menu. */
  onManageWorkspaces?: () => void
  /**
   * Whether the active view has a sidebar for the toggle to control. Views
   * without one (conversations, inbox, settings, the full-screen graph) hide
   * the toggle on wide windows; narrow windows keep it for the navigation drawer.
   */
  hasSidebar: boolean
  /** The Sources sidebar's width in pixels, so the top bar's divider lands on its edge. */
  sidebarWidth?: number
  location: string
  /**
   * Renders the system status controls. A render function, not an element, so
   * the presence check does not build a second, never-inserted copy.
   */
  systemActions?: () => JSX.Element
  /** Reports the system status popover opening and closing. */
  onSystemStatusOpenChange?: (open: boolean) => void
}

const navigationItems = [
  { view: 'knowledge' as const, label: 'Knowledge', icon: BookOpenText },
  {
    view: 'conversations' as const,
    label: 'Conversations',
    icon: MessageCircle,
  },
]

/**
 * The System status popover's anchor: ui-sdk positions against any object with
 * `getBoundingClientRect()` and reads it on every check, so the rect follows the
 * bar as it wraps (see systemStatusAnchorRect). The shared Popover types
 * `anchorRef` as an element, though ui-sdk takes this virtual anchor as well.
 */
function systemStatusAnchor(trigger: HTMLElement | undefined): HTMLElement | undefined {
  if (!trigger) return undefined
  const anchor = {
    getBoundingClientRect() {
      const bar = trigger.closest<HTMLElement>('[data-slot="shell-top-bar"]') ?? undefined
      const rect = systemStatusAnchorRect(trigger, bar)
      return rect ? DOMRect.fromRect(rect) : trigger.getBoundingClientRect()
    },
  }
  return anchor as unknown as HTMLElement
}

// Dictation loads on demand, so the framework voice layer stays out of the startup chunk. When it
// cannot be fetched (the runtime is restarting or was updated), search goes on without it.
const DictationButton = lazy(() =>
  import('@/voice/SearchDictationButton').then(
    (module) => ({ default: module.SearchDictationButton }),
    () => ({ default: () => null })
  )
)

/** The toolbar slots Cortana fills in the shared shell. */
function headerSlots(props: HeaderProps) {
  const actionsRef = { current: null as HTMLButtonElement | null }
  const [systemOpen, setSystemOpenState] = createSignal(false)
  const setSystemOpen = (open: boolean) => {
    setSystemOpenState(open)
    props.onSystemStatusOpenChange?.(open)
  }
  const [statusTrigger, setStatusTrigger] = createSignal<HTMLElement>()
  const navigation = useCortanaNavigation()
  const searchForm = { current: null as HTMLFormElement | null }
  // The final dictation text, handed to the next submit so it never reads a query write that
  // has not settled yet.
  const dictatedQuery = { current: null as string | null }
  // The search text being written. A past search stays in the box and is not a draft: dictation
  // goes after a draft and replaces anything else.
  const [draftQuery, setDraftQuery] = createSignal<string | null>(null)
  const writeQuery = (text: string) => {
    setDraftQuery(text)
    props.onQueryChange(text)
  }
  // Mapped once per workspace object, so the switcher's rows keep their
  // identity. The mark is a render function: the switcher draws it only where
  // it is shown (the trigger and the open menu's row), and each draw is live.
  const workspaceOptions = mapArray(
    () => props.workspaces ?? [],
    (item) => ({
      id: item.id,
      name: item.name,
      mark: () => <WorkspaceLogo workspace={item} size="small" />,
    })
  )
  return {
    navigation: (
      <Show when={!navigation.isMobile()}>
        <div class="flex items-center gap-1" role="group" aria-label="Search history">
          <Button
            tooltip={
              props.canGoBack ? 'Return to the previous search query' : 'No previous search query'
            }
            variant="ghost"
            size="icon-sm"
            aria-label="Previous search query"
            disabled={!props.canGoBack}
            onClick={props.onHistoryBack}
          >
            <ArrowLeft aria-hidden="true" />
          </Button>
          <Button
            tooltip={
              props.canGoForward ? 'Return to the next search query' : 'No next search query'
            }
            variant="ghost"
            size="icon-sm"
            aria-label="Next search query"
            disabled={!props.canGoForward}
            onClick={props.onHistoryForward}
          >
            <ArrowRight aria-hidden="true" />
          </Button>
        </div>
      </Show>
    ),
    workspace: (
      // Mobile switches workspaces through the drawer's rows; the strip
      // switcher yields the search its width back on small screens.
      <Show when={props.workspaces && props.onWorkspaceChange && !navigation.isMobile()}>
        <WorkspaceSwitcher
          value={props.workspace}
          workspaces={workspaceOptions()}
          onValueChange={(id) => props.onWorkspaceChange?.(id)}
          onManage={props.onManageWorkspaces}
          manageLabel="Manage workspaces…"
          label="Workspaces"
        />
      </Show>
    ),
    title: (
      <Show when={!navigation.isMobile()}>
        <Breadcrumb class="hidden min-w-0 lg:block">
          <BreadcrumbList class="flex-nowrap">
            <BreadcrumbItem class="min-w-0">
              <BreadcrumbPage class="min-w-0">
                <span class="block truncate">{props.location}</span>
              </BreadcrumbPage>
            </BreadcrumbItem>
          </BreadcrumbList>
        </Breadcrumb>
      </Show>
    ),
    actions: (
      <>
        <Popover
          open={props.searchOpen}
          onOpenChange={props.onSearchOpenChange}
          placement="bottom-end"
        >
          <PopoverTrigger
            as={Button}
            ref={(el: HTMLElement) => {
              props.searchTriggerRef.current = el
            }}
            variant="ghost"
            size="icon-sm"
            aria-label="Search and reflect"
            aria-keyshortcuts="Control+K Meta+K"
            tooltip="Search your knowledge or reflect on this objective."
            tooltipShortcut={shortcutLabel('MOD K').split(' ')}
          >
            <Show when={props.loading} fallback={<Search aria-hidden="true" />}>
              <Spinner size="md" label="Searching" />
            </Show>
          </PopoverTrigger>
          <PopoverContent class="w-96" aria-label="Search and reflect">
            <PopoverTitle>Search</PopoverTitle>
            <form
              ref={(el) => (searchForm.current = el)}
              class="flex min-w-0 flex-col gap-2"
              onSubmit={(event) => {
                const dictated = dictatedQuery.current
                dictatedQuery.current = null
                setDraftQuery(null)
                props.onSubmit(event, dictated ?? undefined)
                props.onSearchOpenChange(false)
              }}
            >
              <InputGroup>
                <InputGroupAddon>
                  <Search aria-hidden="true" />
                </InputGroupAddon>
                <InputGroupInput
                  ref={(el) => {
                    props.searchRef.current = el
                  }}
                  aria-label="Search your knowledge"
                  value={props.query}
                  onInput={(event) => writeQuery(event.target.value)}
                />
                <InputGroupAddon align="end">
                  <Loading>
                    <DictationButton
                      size="icon-xs"
                      disabled={props.loading}
                      query={props.query}
                      draft={draftQuery() === props.query}
                      onText={writeQuery}
                      onRestore={(text, draft) => {
                        setDraftQuery(draft ? text : null)
                        props.onQueryChange(text)
                      }}
                      onFinal={(text) => {
                        dictatedQuery.current = text
                        searchForm.current?.requestSubmit()
                        dictatedQuery.current = null
                      }}
                    />
                  </Loading>
                  <Show when={!navigation.isMobile()}>
                    <Kbd>{shortcutLabel('MOD K')}</Kbd>
                  </Show>
                </InputGroupAddon>
              </InputGroup>
              <Button
                tooltip="Reflect on this objective"
                type="button"
                size="xs"
                class="self-end"
                aria-label="Reflect on this objective"
                onClick={() => {
                  setDraftQuery(null)
                  props.onReflect()
                  props.onSearchOpenChange(false)
                }}
                disabled={props.loading || !props.query.trim()}
              >
                <Sparkles aria-hidden="true" />
                <span>Reflect</span>
              </Button>
            </form>
          </PopoverContent>
        </Popover>
        {/* systemActions is a render function, so this presence check does
            not build a discarded copy of the status controls at startup. */}
        <Show when={props.systemActions}>
          <Popover
            open={systemOpen()}
            onOpenChange={setSystemOpen}
            anchorRef={() => systemStatusAnchor(statusTrigger())}
          >
            <PopoverTrigger
              as={Button}
              ref={(el: HTMLElement) => {
                setStatusTrigger(el)
              }}
              variant="ghost"
              size="icon-sm"
              aria-label="System status"
              tooltip="Jobs, services and updates"
            >
              <Activity aria-hidden="true" />
            </PopoverTrigger>
            <PopoverContent
              class="system-status-popover"
              aria-label="System status details"
              onClick={(event: MouseEvent) => {
                if ((event.target as HTMLElement).closest('button, a')) setSystemOpen(false)
              }}
            >
              <PopoverTitle>System status</PopoverTitle>
              <div class="flex flex-col items-start gap-2">{props.systemActions?.()}</div>
            </PopoverContent>
          </Popover>
        </Show>
        <DropdownMenu modal={false} placement="bottom-end">
          <DropdownMenuTrigger
            as={Button}
            ref={(el: HTMLElement) => {
              actionsRef.current = el as HTMLButtonElement
            }}
            variant="outline"
            size="icon-sm"
            aria-label="Actions"
            tooltip="Open workspace actions and search history."
          >
            <MoreVertical aria-hidden="true" />
          </DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuGroup>
              <DropdownMenuLabel>Workspace</DropdownMenuLabel>
              <DropdownMenuItem onSelect={() => props.onOpenSources(actionsRef.current)}>
                Open sources
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={props.onOpenFilters}>Filter documents</DropdownMenuItem>
              <DropdownMenuItem onSelect={() => props.onOpenContext(actionsRef.current)}>
                Open agent context
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={props.onOpenHistory}>Open conversations</DropdownMenuItem>
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
            <DropdownMenuGroup>
              <DropdownMenuLabel>Search history</DropdownMenuLabel>
              <DropdownMenuItem disabled={!props.canGoBack} onSelect={props.onHistoryBack}>
                Previous query
              </DropdownMenuItem>
              <DropdownMenuItem disabled={!props.canGoForward} onSelect={props.onHistoryForward}>
                Next query
              </DropdownMenuItem>
              <DropdownMenuItem
                keyshortcuts="Control+P Meta+P"
                onSelect={() => props.onOpenCommands(actionsRef.current)}
              >
                Command palette
                <DropdownMenuShortcut>{shortcutLabel('MOD P')}</DropdownMenuShortcut>
              </DropdownMenuItem>
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      </>
    ),
  }
}

export type StatusBarProps = { children: JSX.Element; demo: boolean }

export type PanelBoundaryProps = {
  side: 'start' | 'end'
  breakpoint: number
  open: boolean
  title: string
  description: string
  finalFocus: { current: HTMLElement | null }
  onOpenChange: (open: boolean) => void
  children: JSX.Element
}

export function PanelBoundary(props: PanelBoundaryProps) {
  const compact = createMediaQuery(() => `(max-width: ${props.breakpoint - 1}px)`)

  return (
    <Show when={compact()} fallback={props.children}>
      <Sheet open={props.open} onOpenChange={props.onOpenChange}>
        <SheetContent
          // The shared Sheet delegates close-focus to its onCloseAutoFocus
          // hook; the old local sheet took a ref object.
          onCloseAutoFocus={(event: Event) => {
            const target = props.finalFocus?.current
            if (target?.isConnected) {
              event.preventDefault()
              target.focus()
            }
          }}
          side={props.side}
          closeButton={false}
          size="panel"
        >
          <SheetHeader class="sr-only">
            <SheetTitle>{props.title}</SheetTitle>
            <SheetDescription>{props.description}</SheetDescription>
          </SheetHeader>
          {props.children}
        </SheetContent>
      </Sheet>
    </Show>
  )
}

export function StatusBar(props: StatusBarProps) {
  return (
    <SharedStatusBar aria-label="Application status">
      <ScrollArea class="w-full whitespace-nowrap">
        <div class="flex items-center gap-3">
          {props.children}
          <StatusBarSpacer />
          <Show when={props.demo}>
            <Badge variant="secondary">Demo data</Badge>
          </Show>
        </div>
      </ScrollArea>
    </SharedStatusBar>
  )
}

/** The active workspace's mark, with the placeholder tile when none is set. */
function WorkspaceGlyph(props: {
  workspace: WorkspaceOption | undefined
  size: 'small' | 'large'
}) {
  return (
    <Show
      when={props.workspace}
      fallback={
        <EntityIcon
          data-workspace-logo=""
          name="?"
          size={props.size === 'small' ? 'xs' : 'xl'}
          aria-hidden="true"
        />
      }
    >
      {(workspace) => <WorkspaceLogo workspace={workspace()} size={props.size} />}
    </Show>
  )
}

function mobileMenuIcon(item: AccountMenuItem) {
  if (item.icon) return item.icon
  const Icon =
    item.id === 'about'
      ? Info
      : item.id === 'help'
        ? CircleHelp
        : item.id === 'feedback'
          ? Megaphone
          : item.id === 'updates'
            ? RefreshCw
            : Settings2
  return <Icon aria-hidden="true" />
}

// A drawer item is gone once the drawer closes, so the dialog returns focus to the
// drawer's toggle in the toolbar instead.
function dialogOpener(opener: HTMLButtonElement | undefined) {
  if (opener?.isConnected) return opener
  return (
    document.querySelector<HTMLButtonElement>('[data-slot="shell-top-bar-toggle"] button') ?? opener
  )
}

/** The rail, rail footer and narrow-window drawer Cortana fills in the shared shell. */
function navigationSlots(props: {
  navigation: NavigationProps
  workspaces: WorkspaceOption[]
  workspace: string
  onWorkspaceChange: (workspace: string) => void
}) {
  const activeWorkspace = () => props.workspaces.find((item) => item.id === props.workspace)
  const currentView = () => props.navigation.view
  const utilitiesActive = () => currentView() === 'index' || currentView() === 'settings'
  const { isMobile } = useCortanaNavigation()
  let closeDrawer: (() => void) | undefined
  let pendingFrame: number | null = null
  onCleanup(() => {
    if (pendingFrame !== null) window.cancelAnimationFrame(pendingFrame)
  })
  // A destination chosen in the drawer runs once the drawer has closed and returned focus
  // to its toggle, so a dialog it opens restores focus there.
  const runNavigation = (action: () => void) => {
    if (!isMobile() || !closeDrawer) {
      action()
      return
    }
    closeDrawer()
    const startedAt = Date.now()
    const runWhenClosed = () => {
      pendingFrame = null
      const drawerOpen = document.querySelector('[data-mobile="true"][role="dialog"]')
      if (!drawerOpen || Date.now() - startedAt >= 1_000) {
        action()
        return
      }
      pendingFrame = window.requestAnimationFrame(runWhenClosed)
    }
    pendingFrame = window.requestAnimationFrame(runWhenClosed)
  }
  const menuItems = (): AccountMenuItem[] =>
    createAppMenuItems({
      primaryItem: {
        id: 'index',
        label: 'Index',
        icon: <Database aria-hidden="true" />,
        onSelectAfterClose: () => runNavigation(() => props.navigation.onNavigate('index')),
      },
      settingsShortcut: shortcutLabel('MOD,'),
      onAbout: (opener: HTMLButtonElement | undefined) =>
        runNavigation(() => props.navigation.onOpenAbout?.(dialogOpener(opener))),
      onHelp: (opener: HTMLButtonElement | undefined) =>
        runNavigation(() => props.navigation.onOpenHelp?.(dialogOpener(opener))),
      onFeedback: (opener: HTMLButtonElement | undefined) =>
        runNavigation(() => props.navigation.onOpenFeedback?.(opener)),
      onUpdates: (opener: HTMLButtonElement | undefined) =>
        runNavigation(() => props.navigation.onOpenUpdates?.(dialogOpener(opener))),
      onSettings: () => runNavigation(() => props.navigation.onNavigate('settings')),
    })
  const mobileMenuItemActive = (item: AccountMenuItem) =>
    (item.id === 'index' && props.navigation.view === 'index') ||
    (item.id === 'settings' && props.navigation.view === 'settings')
  const navActive = (view: 'knowledge' | 'conversations') =>
    props.navigation.view === view &&
    (view !== 'knowledge' || props.navigation.workspaceTab !== 'graph')

  const destinations = () => (
    <>
      <SideRailSection label="Workspace">
        <For each={navigationItems}>
          {({ view, label, icon: Icon }) => (
            <>
              <SideRailItem
                as="button"
                type="button"
                label={label}
                active={navActive(view)}
                onClick={() => runNavigation(() => props.navigation.onNavigate(view))}
              >
                <Icon aria-hidden="true" />
              </SideRailItem>
              <Show when={view === 'knowledge'}>
                <SideRailItem
                  as="button"
                  type="button"
                  label="Graph"
                  active={
                    props.navigation.view === 'knowledge' &&
                    props.navigation.workspaceTab === 'graph'
                  }
                  onClick={() => runNavigation(props.navigation.onOpenGraph)}
                >
                  <GitFork aria-hidden="true" />
                </SideRailItem>
              </Show>
              <Show when={view === 'conversations'}>
                <SideRailItem
                  as="button"
                  type="button"
                  label="Agent tools"
                  active={props.navigation.view === 'agent-tools'}
                  onClick={() => runNavigation(() => props.navigation.onNavigate('agent-tools'))}
                >
                  <TerminalSquare aria-hidden="true" />
                </SideRailItem>
              </Show>
            </>
          )}
        </For>
      </SideRailSection>
    </>
  )

  const mobileRail = () => (
    <SideRail collapsed={false} aria-label="Cortana navigation">
      <SideRailHeader>
        <WorkspaceGlyph workspace={activeWorkspace()} size="large" />
        <span class="min-w-0 flex-1 pr-2 text-left">
          <span class="block truncate text-sm font-medium">
            {activeWorkspace()?.name ?? 'Choose workspace'}
          </span>
          <span class="block truncate text-xs text-muted-foreground">Workspace</span>
        </span>
      </SideRailHeader>
      <SideRailContent>
        <SideRailSection label="Workspaces">
          <For each={props.workspaces}>
            {(item) => (
              <SideRailItem
                as="button"
                type="button"
                label={item.name}
                active={item.id === props.workspace}
                onClick={() => runNavigation(() => props.onWorkspaceChange(item.id))}
              >
                <WorkspaceGlyph workspace={item} size="small" />
              </SideRailItem>
            )}
          </For>
        </SideRailSection>
        {destinations()}
        <SideRailSection label="App">
          <For
            each={menuItems().filter(
              (item) => !item.platform || item.platform === (isDesktopApp ? 'desktop' : 'web')
            )}
          >
            {(item) => (
              <SideRailItem
                as="button"
                type="button"
                label={item.label}
                active={mobileMenuItemActive(item)}
                disabled={item.disabled}
                onClick={(event) => item.onSelectAfterClose?.(event.currentTarget)}
              >
                {mobileMenuIcon(item)}
              </SideRailItem>
            )}
          </For>
        </SideRailSection>
      </SideRailContent>
      <SideRailFooter>
        <SideRailItem
          as="button"
          type="button"
          label="Inbox"
          active={props.navigation.view === 'inbox'}
          onClick={() => runNavigation(() => props.navigation.onNavigate('inbox'))}
        >
          <Inbox aria-hidden="true" />
        </SideRailItem>
      </SideRailFooter>
    </SideRail>
  )

  return {
    rail: destinations(),
    footer: (
      <>
        <SideRailItem
          as="button"
          type="button"
          label="Inbox"
          active={props.navigation.view === 'inbox'}
          onClick={() => props.navigation.onNavigate('inbox')}
        >
          <Inbox aria-hidden="true" />
        </SideRailItem>
        <AccountMenu
          items={menuItems()}
          platform={isDesktopApp ? 'desktop' : 'web'}
          authenticated={false}
          showSession={false}
          label="User settings"
          railTrigger
          placement="right-end"
          gutter={4}
          hideArrow
          data-active={utilitiesActive() ? '' : undefined}
        />
      </>
    ),
    drawer: (close: () => void) => {
      closeDrawer = close
      onCleanup(() => {
        if (closeDrawer === close) closeDrawer = undefined
      })
      return mobileRail()
    },
  }
}

export function ShellProvider(props: {
  children: JSX.Element
  /** Whether the Sources sidebar is open on wide windows; the host persists it. */
  sidebarOpen: () => boolean
  onSidebarOpenChange: (open: boolean) => void
}) {
  const isMobile = createMediaQuery(DEFAULT_NARROW_QUERY)
  return (
    <CortanaNavigationContext
      value={{
        sidebarOpen: props.sidebarOpen,
        setSidebarOpen: props.onSidebarOpenChange,
        isMobile,
      }}
    >
      {props.children}
    </CortanaNavigationContext>
  )
}

/**
 * Cortana in the framework's shared shell: the rail, toolbar and narrow-window drawer are
 * the framework's; the destinations, toolbar controls and views are Cortana's.
 */
export function ApplicationShell(props: {
  header: HeaderProps
  navigation: NavigationProps
  workspaces: WorkspaceOption[]
  workspace: string
  onWorkspaceChange: (workspace: string) => void
  status: JSX.Element
  children: JSX.Element
}) {
  const navigation = useCortanaNavigation()
  const toolbar = headerSlots(props.header)
  const rail = navigationSlots({
    navigation: props.navigation,
    get workspaces() {
      return props.workspaces
    },
    get workspace() {
      return props.workspace
    },
    onWorkspaceChange: props.onWorkspaceChange,
  })
  return (
    <FrameworkApplicationShell
      class="m7-production-shell"
      name="Cortana"
      mark={<img src="/app-icon.svg" alt="" class="size-9" />}
      destinations={[]}
      activeDestination={props.navigation.view}
      onNavigate={(view) => props.navigation.onNavigate(view as AppView)}
      rail={rail.rail}
      footer={rail.footer}
      drawer={rail.drawer}
      onSearch={props.navigation.onSearch}
      searchLabel="Search knowledge"
      searchKeys={shortcutLabel('MOD K').split(' ')}
      draggable={false}
      pane={
        props.header.hasSidebar
          ? {
              open: navigation.sidebarOpen(),
              onOpenChange: navigation.setSidebarOpen,
              width: props.header.sidebarWidth,
              id: 'm7-sources-sidebar',
            }
          : undefined
      }
      title={toolbar.title}
      navigation={toolbar.navigation}
      workspace={toolbar.workspace}
      actions={toolbar.actions}
      status={props.status}
      content={props.children}
    />
  )
}
