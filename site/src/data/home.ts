/**
 * The landing page's words: one source for the HTML page (src/pages/index.astro) and its Markdown version for
 * agents (src/pages/index.md.ts). Facts come from the docs; each number names where it is from.
 *
 * Voice: technical and dry. Exact, not cold. The product is the subject of feature lines; "you" is the operator.
 */
import { site } from './site';

const headline = 'Self-hosted uptime monitoring and status pages';

export const home = {
  title: `meshuptime: ${headline}`,
  description: 'Monitor services across regions and publish a status page from your own servers.',

  cta: { label: 'Read the quick start', href: '/docs/guide/quick-start/' },

  nav: [
    { label: 'Docs', href: '/docs/' },
    { label: 'API', href: '/docs/api/' },
    { label: 'Compare', href: '#compare' },
    { label: 'Status', href: '/docs/project-status/' },
    { label: 'GitHub', href: site.repoUrl },
  ],

  hero: {
    h1: headline,
    lead: 'Check your services from multiple regions. If one region goes offline, another can still serve your status page.',
    collageLabel: 'Frankfurt is offline. Your proxy routes visitors to London. Virginia is ready to serve the page.',
  },

  mesh: {
    h2: 'No central database',
    text: 'Each node stores incident updates in SQLite. During a network split, pages can differ until the nodes sync.',
    link: { label: 'Read the status page guide', href: '/docs/architecture/status-pages/' },
    frameLabel: 'Frankfurt times out. London serves the status page and JSON summary from its local copy.',
  },

  features: {
    h2: 'How meshuptime works',
    cards: [
      {
        title: 'Use your own domain',
        text: 'Manage DNS and TLS. Route traffic to healthy nodes.',
      },
      {
        title: 'Confirm outages',
        text: 'If a check fails, another node can repeat it.',
      },
      {
        title: 'Secure node traffic',
        text: 'Nodes use post-quantum TLS to verify each other.',
      },
      {
        title: 'Limit API access',
        text: 'Sign in with a passkey. Limit what each script can do.',
      },
    ],
  },

  compare: {
    link: { label: 'See all setups', href: '/compare/' },
  },

  agents: {
    h2: 'Docs for AI agents',
    facts: ['One page: replace the final / with .md', 'All docs: /llms-full.txt', 'OpenAPI 3.1: /openapi.json'],
    link: { label: 'Read llms.txt', href: '/llms.txt' },
    frameLabel: 'A terminal listing the section headings from the Markdown version of this page.',
  },

  faq: {
    h2: 'Common questions',
    link: { label: 'See project status', href: '/docs/project-status/' },
    items: [
      {
        q: 'What can I monitor?',
        a: 'Check HTTP endpoints, TCP ports, TLS certificates and DNS records. Use heartbeats for scheduled jobs.',
      },
      {
        q: 'How do I run meshuptime?',
        a: 'Start one node and the admin console with Docker Compose.',
      },
      {
        q: 'Where can I download it?',
        link: { label: 'GitHub Releases', href: site.releasesUrl },
        a: 'lists versioned container images and Helm charts.',
      },
    ],
  },

  close: {
    h2: 'Try a three-node mesh',
    line: 'Run it locally with Rust and Docker.',
  },

  footer: {
    lede: 'Open-source uptime monitoring in Rust.',
    columns: [
      {
        title: 'Project',
        links: site.projectLinks,
      },
      {
        title: 'Docs',
        links: [
          { label: 'Introduction', href: '/docs/guide/introduction/' },
          { label: 'Concepts', href: '/docs/guide/concepts/' },
          { label: 'API reference', href: '/docs/api/' },
        ],
      },
      {
        title: 'Architecture',
        links: [
          { label: 'Overview', href: '/docs/architecture/overview/' },
          { label: 'Consistency', href: '/docs/architecture/consistency-model/' },
          { label: 'Security', href: '/docs/architecture/security-model/' },
          { label: 'Decisions', href: '/docs/adr/' },
        ],
      },
      {
        title: 'For agents',
        links: [
          { label: 'llms.txt', href: '/llms.txt' },
          { label: 'All docs as text', href: '/llms-full.txt' },
          { label: 'OpenAPI document', href: '/openapi.json' },
          { label: 'This page as Markdown', href: '/index.md' },
        ],
      },
    ],
    legal: 'Apache-2.0 or MIT',
  },
};
