/** Shared by both HTML pages and both Markdown endpoints. Sources describe the named deployment, not a vendor's internal topology. */
export const checkedOn = '2026-12-09';
export const checkedDate = new Intl.DateTimeFormat('en-GB', { dateStyle: 'long', timeZone: 'UTC' }).format(new Date(checkedOn));

export interface ComparisonRow {
  name: string;
  checks: string;
  page: string;
  needs: string;
}

export const fields = [
  { key: 'checks', label: 'Where checks run', short: 'Checks' },
  { key: 'page', label: 'Who serves the page', short: 'Page host' },
  { key: 'needs', label: 'What it depends on', short: 'Depends on' },
] as const;

interface Source { label: string; url: string }
export interface Project extends ComparisonRow {
  note: string;
  sources: Source[];
}

export const comparison = {
  title: 'Uptime monitors and status pages compared',
  intro: 'A probe tells you whether a service answers from one location. A meshuptime full node in that location can also serve the status page from its own replica. Compare these common alternatives by who runs the checks, who serves visitors and what each needs during an outage.',
  tradeoff: 'With a self-hosted page you choose where it runs, but you also own the route to it. A custom domain tells visitors the address; it does not tell them who keeps the page available.',
  method: 'The sources describe the documented setup for each product. Probe locations are not a count of page replicas, and the order is not a market-share ranking.',
};

const openStatusGuide = { label: 'Hosted and self-hosted architecture', url: 'https://www.openstatus.dev/docs/guides/self-hosting-openstatus' };

const products = {
  mesh: {
    name: 'meshuptime',
    checks: 'Your nodes, in rotation or together',
    page: 'Any enabled full node',
    needs: 'Your DNS, TLS and healthy routing',
    note: 'Choose this when your own regions need to serve the page. Each full node can check services and build an HTML page and JSON summary from its local SQLite replica. Route to public listeners that pass /_readyz. Three nodes behind one failed proxy are still unreachable; separated replicas may show different incident updates until Corrosion syncs them.',
    sources: [
      { label: 'Full nodes and local data', url: '/docs/architecture/overview/' },
      { label: 'Check placement', url: '/docs/architecture/monitoring/' },
      { label: 'Page serving and routing', url: '/docs/architecture/status-pages/' },
      { label: 'Consistency during a partition', url: '/docs/architecture/consistency-model/' },
      { label: 'Implementation status', url: '/docs/project-status/' },
    ],
  },
  robot: {
    name: 'UptimeRobot',
    checks: 'UptimeRobot regions',
    page: 'UptimeRobot',
    needs: 'Hosted monitors and page',
    note: 'Choose this to start checking endpoints and share their status without running a server. Pick the monitors to show on the hosted page; a custom domain still points to UptimeRobot. The company reports 3.5M+ users.',
    sources: [
      { label: 'Monitoring locations', url: 'https://uptimerobot.com/location-specific-monitoring/' },
      { label: 'Hosted status pages', url: 'https://uptimerobot.com/status-page/' },
      { label: 'Reported user count', url: 'https://uptimerobot.com/' },
    ],
  },
  better: {
    name: 'Better Stack Uptime',
    checks: 'Better Stack regions',
    page: 'Better Stack',
    needs: 'Hosted monitoring and incident service',
    note: 'Useful when the same on-call team wants checks, escalation and a customer page in one service. Region selection changes where Better Stack tests your URL. Your status subdomain points to its page service.',
    sources: [
      { label: 'Locations and regions', url: 'https://betterstack.com/docs/uptime/locations-and-regions/' },
      { label: 'Incident management and on-call', url: 'https://betterstack.com/incident-management' },
      { label: 'Status page setup', url: 'https://betterstack.com/docs/uptime/getting-started-with-status-pages/' },
      { label: 'Custom subdomain routing', url: 'https://betterstack.com/docs/uptime/custom-subdomain/' },
    ],
  },
  openHosted: {
    name: 'OpenStatus (hosted)',
    checks: 'Public or private probes',
    page: 'OpenStatus',
    needs: 'OpenStatus hosted services',
    note: 'Select public regions without deploying a probe, or add one on a private network. That private probe sends measurements to OpenStatus; visitors still go to the hosted page.',
    sources: [openStatusGuide, { label: 'Hosted status page', url: 'https://www.openstatus.dev/status-page' }],
  },
  openSelf: {
    name: 'OpenStatus (self-hosted)',
    checks: 'Your private probes',
    page: 'Your status-page service',
    needs: 'Ingest, storage and page service',
    note: 'Use the full stack if you want to run OpenStatus yourself. Each location needs a probe; it sends results to ingest, while a separate service serves the page. Adding a probe does not add a page replica. There is also a lighter page-only install without monitoring.',
    sources: [openStatusGuide, { label: 'Page-only deployment', url: 'https://www.openstatus.dev/docs/guides/self-host-status-page-only' }],
  },
  datadog: {
    name: 'Datadog Synthetic Monitoring',
    checks: 'Managed or private locations',
    page: 'Datadog Status Pages',
    needs: 'Synthetics for tests; Status Pages for notices',
    note: 'Run browser journeys or API tests alongside your existing Datadog monitors. The customer-facing page is a separate Incident Response product: you publish notices there. Installing a private test worker does not install a page server.',
    sources: [
      { label: 'Synthetic tests', url: 'https://docs.datadoghq.com/synthetics/' },
      { label: 'Private locations', url: 'https://docs.datadoghq.com/synthetics/platform/private_locations/' },
      { label: 'Datadog Status Pages', url: 'https://docs.datadoghq.com/incident_response/status_pages/' },
    ],
  },
  pingdom: {
    name: 'Pingdom / SolarWinds',
    checks: 'Provider probes',
    page: 'Provider-hosted public status page',
    needs: 'Pingdom or SolarWinds Observability SaaS',
    note: 'If you already have Pingdom uptime checks, its public page can show them without giving visitors an account. SolarWinds documents how checks map to website and URI entities after migration to Observability SaaS, which has its own public status page.',
    sources: [
      { label: 'Pingdom probes', url: 'https://documentation.solarwinds.com/en/success_center/pingdom/content/topics/pingdom-probe-servers-ip-addresses.htm' },
      { label: 'Pingdom public page', url: 'https://documentation.solarwinds.com/en/success_center/pingdom/content/topics/public-status-page.htm' },
      { label: 'Migration guide', url: 'https://documentation.solarwinds.com/en/success_center/observability/content/intro/websites/migrate-pingdom.htm' },
      { label: 'Observability public page', url: 'https://documentation.solarwinds.com/en/success_center/observability/content/intro/websites/public-status-page.htm' },
    ],
  },
  checkly: {
    name: 'Checkly',
    checks: 'Checkly locations or private agents',
    page: 'Checkly status page',
    needs: 'Hosted service and your test definitions',
    note: 'A good fit when a passing checkout journey matters more than a successful HTTP response. Define Playwright or API checks in code and connect failures to page components. Private agents run tests; Checkly publishes the page.',
    sources: [
      { label: 'Checks and a status page in code', url: 'https://www.checklyhq.com/docs/guides/communicate-availability/' },
      { label: 'Private locations', url: 'https://www.checklyhq.com/docs/platform/private-locations/overview/' },
    ],
  },
  atlassian: {
    name: 'Atlassian Statuspage',
    checks: 'External monitors only',
    page: 'Atlassian Statuspage',
    needs: 'Manual or integrated updates',
    note: 'Choose Statuspage to communicate an incident from outside your infrastructure. Statuspage does no direct monitoring. Responders can post updates themselves or connect a monitoring tool or the API to keep components current.',
    sources: [
      { label: 'What Statuspage does', url: 'https://support.atlassian.com/statuspage/docs/what-is-statuspage/' },
      { label: 'Custom domain and SSL', url: 'https://support.atlassian.com/statuspage/docs/set-a-custom-domain-and-ssl/' },
    ],
  },
  instatus: {
    name: 'Instatus',
    checks: 'Instatus regions or an external monitor',
    page: 'Instatus',
    needs: 'Hosted page and its update source',
    note: 'Use the built-in website checks or keep your current monitor and connect it to the page. Instatus can publish an incident and notify subscribers on failure. With an external monitor, fresh automatic updates also depend on that integration.',
    sources: [
      { label: 'Website monitoring', url: 'https://instatus.com/help/monitoring/website' },
      { label: 'Monitoring integrations', url: 'https://instatus.com/help/integrations' },
      { label: 'Public page', url: 'https://instatus.com/help/status-page/public-page' },
    ],
  },
  incident: {
    name: 'incident.io',
    checks: 'Connected monitoring tools',
    page: 'incident.io Status Pages',
    needs: 'Incident workflow and published updates',
    note: 'Useful when responders decide what customers should hear. Alerts can open an incident; publishing its first update makes it visible on the page. A failing check and a public announcement are separate events.',
    sources: [
      { label: 'Alerts and incident creation', url: 'https://docs.incident.io/incidents/auto-create' },
      { label: 'Publishing incidents', url: 'https://docs.incident.io/status-pages/publishing-incidents' },
      { label: 'Status Pages', url: 'https://incident.io/status-pages' },
    ],
  },
  kuma: {
    name: 'Uptime Kuma',
    checks: 'Your host or Globalping',
    page: 'Your Kuma instance',
    needs: 'One app and its database',
    note: 'One server is straightforward to install and back up. It runs checks and serves status pages with SQLite or MariaDB. A Globalping monitor gives another vantage point, but it cannot serve the Kuma page if your instance stops.',
    sources: [
      { label: 'Project and status pages', url: 'https://github.com/louislam/uptime-kuma' },
      { label: 'Status pages on your own domain', url: 'https://github.com/louislam/uptime-kuma/wiki/Status-Page' },
      { label: 'Maintainer on distributed deployments', url: 'https://github.com/louislam/uptime-kuma/issues/6394' },
      { label: 'Globalping monitor locations', url: 'https://github.com/louislam/uptime-kuma/issues/6869' },
      { label: '2.5.13 (Node.js and Vue, MIT)', url: 'https://github.com/louislam/uptime-kuma/releases/tag/2.5.13' },
    ],
  },
  gatus: {
    name: 'Gatus',
    checks: 'Your instance or pushed results',
    page: 'Your Gatus dashboard',
    needs: 'Gatus; optional persistent storage',
    note: 'Choose Gatus for checks defined in configuration and a dashboard in the same process. Other systems can push results into that dashboard. In a single-instance install, losing the instance takes its dashboard offline.',
    sources: [
      { label: 'Checks, external results and storage', url: 'https://github.com/TwiN/gatus' },
      { label: 'HA discussion', url: 'https://github.com/TwiN/gatus/issues/176' },
      { label: 'v5.38.0 (Go, Apache-2.0)', url: 'https://github.com/TwiN/gatus/releases/tag/v5.38.0' },
    ],
  },
  oneuptime: {
    name: 'OneUptime',
    checks: 'Probes you assign to a monitor',
    page: 'Your OneUptime deployment',
    needs: 'Postgres, ClickHouse and Valkey',
    note: 'OneUptime brings probes, incident management and pages into one platform and also offers hosting. For the self-hosted option, the Helm setup can replicate application services and databases. You operate those stores as well as the probes.',
    sources: [
      { label: 'Custom probes', url: 'https://oneuptime.com/docs/en/probe/custom-probe' },
      { label: 'Self-hosted architecture and recovery', url: 'https://oneuptime.com/enterprise/self-hosted' },
      { label: 'Status pages', url: 'https://oneuptime.com/product/status-page' },
      { label: '18.4.0 (TypeScript, Apache-2.0 outside ee/)', url: 'https://github.com/OneUptime/oneuptime/releases/tag/18.4.0' },
    ],
  },
  kener: {
    name: 'Kener',
    checks: 'Your Kener deployment',
    page: 'Your Kener app',
    needs: 'Redis and a SQL database',
    note: 'Kener combines a customizable status page with monitors, incidents and subscriptions. SQLite works for one instance. For multiple app instances, the database and Redis remain services you must keep available.',
    sources: [
      { label: 'Pages and monitors', url: 'https://kener.ing/docs' },
      { label: 'Database setup', url: 'https://kener.ing/docs/v4/setup/database-setup' },
      { label: 'Redis setup', url: 'https://kener.ing/docs/v4/setup/redis-setup' },
      { label: 'v4.2.2 (SvelteKit and Node.js, MIT)', url: 'https://github.com/rajnandan1/kener/releases/tag/v4.2.2' },
    ],
  },
  checkmate: {
    name: 'Checkmate',
    checks: 'Primary or dedicated workers',
    page: 'Your Checkmate app',
    needs: 'Primary and shared MongoDB',
    note: 'Add worker machines to spread checks across hosts. Workers connect to the same MongoDB and expose health endpoints. They do not replace the primary application that visitors use for the status page.',
    sources: [
      { label: 'Project and status pages', url: 'https://github.com/bluewave-labs/checkmate' },
      { label: 'Distributed workers', url: 'https://checkmate.so/docs/getting-started/distributed-workers' },
      { label: 'v4.2.1 (TypeScript, AGPL-3.0)', url: 'https://github.com/bluewave-labs/checkmate/releases/tag/v4.2.1' },
    ],
  },
  upptime: {
    name: 'Upptime',
    checks: 'Actions runners or Globalping',
    page: 'GitHub Pages',
    needs: 'GitHub Actions, Issues and Pages',
    note: 'Keep the configuration and incident history in a GitHub repository without running a page server. A stopped workflow can leave the page reachable but with old results. The published site and the checks depend on different GitHub services.',
    sources: [
      { label: 'How Upptime works', url: 'https://upptime.js.org/docs/' },
      { label: 'Runners and Globalping', url: 'https://upptime.js.org/docs/configuration/' },
      { label: 'uptime-monitor v1.46.5 (TypeScript, MIT)', url: 'https://github.com/upptime/uptime-monitor/releases/tag/v1.46.5' },
    ],
  },
} satisfies Record<string, Project>;

/** The short feature comparison links each row to the deployment notes and their primary sources. */
export function productId(project: Project): string {
  return `product-${project.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/-$/, '')}`;
}

export const featureColumns = [
  { key: 'checks', label: 'Multi-region checks' },
  { key: 'replicas', label: 'Regional page replicas' },
  { key: 'hosted', label: 'Vendor-hosted page' },
  { key: 'self', label: 'Self-hosted page' },
  { key: 'domain', label: 'Custom domain' },
] as const;

export const featureGuide = {
  title: 'Compare uptime features',
  intro: 'A hosted page can stay up during your outage. Regional page replicas let your own checking nodes serve the same page from local data.',
  scope: 'Marks describe the documented product options, across plans. They do not rate a vendor’s own redundancy. OpenStatus offers two deployments; Uptime Kuma can use Globalping for remote checks.',
};

export const states = {
  yes: { mark: '✓', label: 'Yes' },
  no: { mark: '×', label: 'No' },
  conditional: { mark: '◐', label: 'Depends' },
} as const;

interface FeatureCell { state: keyof typeof states; note?: string }
type Features = Record<(typeof featureColumns)[number]['key'], FeatureCell>;
const yes: FeatureCell = { state: 'yes' };
const no: FeatureCell = { state: 'no' };
const featureRow = (p: Project, features: Features, name = p.name) => ({ name, id: productId(p), features });
export function featureNotes(features: Features): string {
  return featureColumns.map((col) => features[col.key].note).filter(Boolean).join(' · ');
}
export const featureRows = [
  featureRow(products.mesh, {
    checks: yes, replicas: { state: 'yes', note: 'You route traffic' }, hosted: no,
    self: { state: 'yes', note: 'Run your own nodes' }, domain: yes,
  }),
  featureRow(products.robot, { checks: yes, replicas: no, hosted: yes, self: no, domain: { state: 'yes', note: 'Paid custom domains' } }),
  featureRow(products.better, { checks: yes, replicas: no, hosted: yes, self: no, domain: yes }),
  featureRow(products.openHosted, {
    checks: yes, replicas: no, hosted: yes, self: { state: 'yes', note: 'Separate self-hosted edition' }, domain: yes,
  }, 'OpenStatus'),
  featureRow(products.atlassian, {
    checks: { state: 'no', note: 'Checks run in an external monitor' }, replicas: no, hosted: yes, self: no, domain: yes,
  }),
  featureRow(products.kuma, {
    checks: { state: 'conditional', note: 'Remote checks via Globalping' }, replicas: no, hosted: no, self: yes, domain: yes,
  }),
];

export const groups = [
  {
    id: 'hosted-monitoring', title: 'Managed uptime checks',
    intro: 'Start here if you want several outside views of an endpoint and no monitoring servers to maintain.',
    projects: [products.robot, products.better, products.openHosted],
  },
  {
    id: 'synthetics', title: 'Website and API testing',
    intro: 'For a broken sign-in or checkout, a browser journey can catch a failure that a simple uptime check misses.',
    projects: [products.datadog, products.pingdom, products.checkly],
  },
  {
    id: 'incident-pages', title: 'Incident communication',
    intro: 'Start with the page if the main job is to tell customers what is affected, what responders know and when to expect another update.',
    projects: [products.atlassian, products.instatus, products.incident],
  },
  {
    id: 'self-hosted', title: 'Self-hosted monitoring and pages',
    intro: 'If you choose where the software runs, decide whether a second machine should run more checks, serve another copy of the page, or do both.',
    projects: [products.mesh, products.openSelf, products.kuma, products.gatus, products.oneuptime, products.kener, products.checkmate],
  },
  {
    id: 'git-workflow', title: 'Monitoring from a Git repository',
    intro: 'A repository can be the record of uptime and incidents while a separate service delivers the page.',
    projects: [products.upptime],
  },
];

export const related = [
  { name: 'Statping-ng', url: 'https://github.com/statping-ng/statping-ng', why: 'a self-hosted status page with checks' },
  { name: 'Cachet', url: 'https://github.com/cachethq/cachet', why: 'a status page for publishing incidents and component updates' },
  { name: 'Healthchecks', url: 'https://github.com/healthchecks/healthchecks', why: 'heartbeat monitoring for jobs that call home' },
];
