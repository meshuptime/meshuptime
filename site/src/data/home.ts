/**
 * The landing page's words: one source for the HTML page (src/pages/index.astro) and its Markdown version for
 * agents (src/pages/index.md.ts). Facts come from the docs; each number names where it is from.
 *
 * Voice: technical and dry. Exact, not cold. The product is the subject of feature lines; "you" is the operator.
 */
import { site } from './site';

export const home = {
  title: 'meshuptime: uptime checks and status pages at the edge',
  description:
    'Run uptime checks across regions and serve your status page from any healthy full node. Each one answers visitors with HTML or JSON from its own replica.',

  cta: { label: 'Read the quick start', href: '/docs/guide/quick-start/' },

  nav: [
    { label: 'Docs', href: '/docs/' },
    { label: 'API', href: '/docs/api/' },
    { label: 'Compare', href: '#compare' },
    { label: 'Status', href: '/docs/project-status/' },
    { label: 'GitHub', href: site.repoUrl },
  ],

  hero: {
    h1: 'Uptime pages from any full node',
    lead: 'Checks in 3 regions can still leave the status page on one host. Each meshuptime full node can also serve that page from its own replica.',
    collageLabel:
      'Three full nodes in London, Frankfurt and Virginia. When Frankfurt goes offline, the proxy routes visitors to London. Its local replica serves both the HTML page and summary.json.',
  },

  mesh: {
    h2: 'Why we built meshuptime',
    text: 'When one host runs your checks and serves the only status page, losing it stops both. We built meshuptime so teams could run their own monitors and still tell visitors what happened.',
    example: 'Put a full node at each regional edge. If Frankfurt goes offline, your proxy can send visitors to London. London serves the HTML page and JSON summary from a local snapshot without calling Frankfurt.',
    link: { label: 'See how nodes serve pages', href: '/docs/architecture/status-pages/' },
    frameLabel:
      'An operator checks the origins: Frankfurt does not answer, but London is ready. A visitor reads the shop status page and its JSON summary through the same public hostname.',
  },

  statement: {
    h2: 'How meshuptime copies an update',
    text: 'There is no leader or central database. Every full node keeps page definitions, check verdicts and incidents in SQLite. Corrosion shares changes; raw probe timings stay local. During a network split, visitors can see different updates until the replicas sync.',
  },

  features: {
    h2: 'Inside a meshuptime node',
    cards: [
      {
        title: 'Status pages on your domain',
        text: 'You manage DNS and TLS. Check /_readyz on each public listener before routing visitors to it.',
      },
      {
        title: 'How nodes confirm a failure',
        text: 'Nodes take turns checking a site, and the next node checks a failure again. Or every node checks, and a majority decides.',
      },
      {
        title: 'Post-quantum TLS between nodes',
        text: 'Nodes agree keys with X25519MLKEM768 and sign with ML-DSA-65. A node that fails the check never starts.',
      },
      {
        title: 'Passkeys and scoped API tokens',
        text: 'The admin console and the API use passkeys; scripts use scoped API tokens; every change goes to the audit log.',
      },
    ],
  },

  compare: {
    link: { label: 'See all setups', href: '/compare/' },
  },

  agents: {
    h2: 'Docs that agents can read',
    text: 'Fetch just the docs your agent needs.',
    facts: ['One guide: append .md to its docs URL.', 'All docs: fetch /llms-full.txt.', 'OpenAPI 3.1: fetch /openapi.json.'],
    link: { label: 'Read llms.txt', href: '/llms.txt' },
    frameLabel: 'A terminal fetching this site’s llms.txt: the project name, its one-paragraph summary and the list of documentation sets.',
  },

  faq: {
    h2: 'Questions',
    text: 'About the project as it stands today.',
    built: ['Public status pages', 'Mesh and liveness', 'Post-quantum transport', 'Checks and health', 'Incidents and announcements', 'Alerts and live admin events', 'Passkeys and scoped tokens', 'API and TypeScript SDK', 'Helm chart for Kubernetes'],
    link: { label: 'Read the project status', href: '/docs/project-status/' },
    items: [
      {
        q: 'Can I monitor my sites with meshuptime today?',
        a: 'Yes. Add HTTP, TCP, TLS, DNS or heartbeat checks, then publish the ones visitors should see. They can follow live changes or subscribe by feed. Probe targets and node names stay private.',
      },
      {
        q: 'Does meshuptime need Postgres, Redis or Kubernetes?',
        a: 'No. A node is one meshuptime process and one Corrosion agent with its own SQLite file. A single node runs the same code as a mesh.',
      },
      {
        q: 'What does a meshuptime node do when the network splits?',
        a: 'Each side keeps serving the API and accepting writes. When the link returns the replicas sync, and every node computes the same monitor configuration from the same revisions.',
      },
      {
        q: 'Is there a meshuptime release I can install?',
        link: { label: 'GitHub Releases', href: site.releasesUrl },
        a: 'lists tagged images and the matching Helm chart. To build a node from source, run docker compose up --build.',
      },
      {
        q: 'Can AI agents read the meshuptime docs?',
        a: 'Yes. /llms.txt lists everything, every page has a Markdown version at its address plus .md, and the API is described at /openapi.json.',
      },
    ],
  },

  close: {
    h2: 'Try a three-node mesh',
    line: 'Run it on your laptop from a checkout with Rust and Docker.',
  },

  footer: {
    lede: 'Decentralized uptime monitoring and status page backend, written in Rust.',
    columns: [
      {
        title: 'Project',
        links: site.projectLinks,
      },
      {
        title: 'Docs',
        links: [
          { label: 'Introduction', href: '/docs/guide/introduction/' },
          { label: 'Quick start', href: '/docs/guide/quick-start/' },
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
