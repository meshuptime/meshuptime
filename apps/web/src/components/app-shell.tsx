import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import { ChevronDownIcon, LogOutIcon, MoonIcon, SunIcon, UserRoundIcon } from 'lucide-react'
import { useSyncExternalStore, type CSSProperties, type ReactNode } from 'react'
import { api, unwrap } from '@/api/client'
import { nodeStore } from '@/api/node-store'
import { sessionStore } from '@/api/session-store'
import { sessionQuery } from '@/auth/session'
import { Logo } from '@/components/brand/logo'
import { Wordmark } from '@/components/brand/wordmark'
import { ConsolePageHeader } from '@/components/console-page-header'
import { activeNav, visibleNav } from '@/components/nav'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import {
  Sidebar,
  SidebarContent,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarProvider,
  SidebarTrigger,
  useSidebar,
} from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { setTheme, useTheme } from '@/lib/theme'
import { cn } from '@/lib/utils'
import { LiveIndicator } from '@/live/live-indicator'

function useLastNodeId(): string | null {
  return useSyncExternalStore(nodeStore.subscribe, () => nodeStore.lastNodeId, () => null)
}

function ThemeToggle() {
  const theme = useTheme()
  const next = theme === 'dark' ? 'light' : 'dark'
  return (
    <Button
      variant="ghost"
      size="icon"
      className="text-muted-foreground max-md:size-11"
      aria-label={`Switch to ${next} theme`}
      onClick={() => setTheme(next)}
    >
      {theme === 'dark' ? <SunIcon /> : <MoonIcon />}
    </Button>
  )
}

function UserMenu() {
  const { data: session } = useQuery(sessionQuery)
  const qc = useQueryClient()
  const navigate = useNavigate()
  const signOut = useMutation({
    mutationFn: () => unwrap(api.POST('/api/v1/auth/logout')),
    onSuccess: async () => {
      qc.clear()
      sessionStore.set(null)
      await navigate({ to: '/login', search: { redirect: undefined } })
    },
  })
  const user = session?.principal.user
  const isToken = session?.principal.kind === 'token'
  const name = isToken ? 'Cluster token' : (user?.username ?? user?.display_name ?? user?.email ?? session?.principal.kind ?? 'account')
  const role = isToken ? undefined : (user?.role ?? session?.principal.kind)

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" aria-label="User menu" className="min-w-0 max-md:size-11 max-md:px-0 md:gap-2">
          <UserRoundIcon aria-hidden className="text-muted-foreground" />
          <span className="hidden max-w-32 truncate md:block">{name}</span>
          <ChevronDownIcon aria-hidden className="hidden size-3 text-muted-foreground md:block" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-48 max-w-[min(20rem,calc(100vw-2rem))] wrap-anywhere">
        <DropdownMenuLabel className="font-normal">
          <div className="text-sm font-medium">{name}</div>
          {role && <div className="text-muted-foreground text-xs">{role}</div>}
        </DropdownMenuLabel>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={() => signOut.mutate()}>
          <LogOutIcon />
          Sign out
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function ConsoleNavigation({ pathname }: { pathname: string }) {
  const { data: session } = useQuery(sessionQuery)
  const { isMobile, setOpenMobile } = useSidebar()
  type Item = ReturnType<typeof visibleNav>[number]
  const groups = new Map<Item['group'], Item[]>()
  for (const item of session ? visibleNav(session) : []) {
    const group = groups.get(item.group)
    if (group) group.push(item)
    else groups.set(item.group, [item])
  }
  const selected = activeNav(pathname)

  return (
    <Sidebar collapsible="icon" className="border-sidebar-border">
      <SidebarHeader className="h-14 shrink-0 flex-row items-center gap-2.5 border-b border-sidebar-border px-4 group-data-[collapsible=icon]:justify-center group-data-[collapsible=icon]:px-0">
        <Logo aria-hidden className="size-6 shrink-0" />
        <Wordmark className="text-base group-data-[collapsible=icon]:sr-only" />
      </SidebarHeader>
      <SidebarContent id="console-navigation" role="navigation" aria-label="Main" className="gap-2 px-2.5 py-3 group-data-[collapsible=icon]:overflow-y-auto group-data-[collapsible=icon]:px-2">
        {[...groups].map(([group, items]) => (
          <SidebarGroup key={group} className="p-0" role="group" aria-label={group}>
            {group !== 'Account' && (
              <SidebarGroupLabel aria-hidden className="h-6 px-2.5 text-xs font-medium text-muted-foreground group-data-[collapsible=icon]:hidden">
                {group}
              </SidebarGroupLabel>
            )}
            <SidebarGroupContent>
              <SidebarMenu className="gap-0.5">
                {items.map((item) => (
                  <SidebarMenuItem key={item.to}>
                    <SidebarMenuButton
                      asChild
                      isActive={selected?.to === item.to}
                      tooltip={item.label}
                      className={cn(
                        'h-8.5 gap-2.5 px-2.5 font-medium text-muted-foreground data-active:bg-sidebar-accent data-active:text-foreground',
                        'focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring focus-visible:ring-0',
                        'max-md:min-h-11 data-active:[&_svg]:text-sidebar-primary',
                      )}
                    >
                      <Link
                        to={item.to}
                        aria-current={selected?.to === item.to && pathname !== item.to ? 'location' : undefined}
                        activeOptions={{ exact: true }}
                        activeProps={{ 'aria-current': 'page' }}
                        onClick={(event) => {
                          if (isMobile && event.button === 0 && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey) {
                            setOpenMobile(false)
                          }
                        }}
                      >
                        <item.icon aria-hidden />
                        <span className="group-data-[collapsible=icon]:sr-only">{item.label}</span>
                      </Link>
                    </SidebarMenuButton>
                  </SidebarMenuItem>
                ))}
              </SidebarMenu>
            </SidebarGroupContent>
          </SidebarGroup>
        ))}
      </SidebarContent>
    </Sidebar>
  )
}

export function AppShell({ children }: { children: ReactNode }) {
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const customHeader = useRouterState({ select: (s) => s.matches.some((match) => match.staticData.consoleHeader === 'custom') })
  const nodeId = useLastNodeId()
  const entry = activeNav(pathname)

  return (
    <TooltipProvider>
      <SidebarProvider style={{ '--sidebar-width': '13.75rem', '--sidebar-width-icon': '3.25rem' } as CSSProperties}>
        <a
          href="#console-main"
          className="sr-only z-50 rounded-md bg-background px-3 py-2 text-sm font-medium focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:outline-2 focus:outline-ring"
        >
          Skip to content
        </a>
        <ConsoleNavigation pathname={pathname} />
        <SidebarInset className="min-w-0">
          <header aria-label="Console toolbar" className="flex h-14 min-w-0 shrink-0 items-center gap-1 border-b px-1 min-[22rem]:gap-2 min-[22rem]:px-3 sm:px-5">
            <SidebarTrigger className="size-8 text-muted-foreground aria-expanded:bg-transparent aria-expanded:text-muted-foreground aria-expanded:hover:bg-muted max-md:size-11" />
            {entry && (
              <span className="min-w-0 truncate text-xs font-medium text-muted-foreground min-[22rem]:text-sm">
                {entry.group}
              </span>
            )}
            <div className="ml-auto flex shrink-0 items-center gap-1 sm:gap-2">
              <LiveIndicator />
              {nodeId && (
                <span className="hidden whitespace-nowrap text-muted-foreground font-mono text-xs lg:inline" title={nodeId}>
                  node {nodeId.slice(0, 8)}
                </span>
              )}
              <ThemeToggle />
              <UserMenu />
            </div>
          </header>
          <main id="console-main" tabIndex={-1} className="mx-auto w-full min-w-0 max-w-[96rem] flex-1 space-y-5 px-4 py-5 sm:px-6 sm:py-6 lg:px-8">
            {!customHeader && entry && <ConsolePageHeader title={entry.label} />}
            {children}
          </main>
        </SidebarInset>
      </SidebarProvider>
    </TooltipProvider>
  )
}
