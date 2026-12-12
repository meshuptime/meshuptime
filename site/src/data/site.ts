import { REPO_URL } from '../lib/docs';

/** Site-wide strings shared by the Starlight config, llms.txt and the landing page. */
export const site = {
  name: 'meshuptime',
  tagline: 'Distributed by design.',
  description:
    'Self-hosted uptime monitoring and status pages. Full nodes check services across regions and serve public HTML and JSON from their own replicas, with no leader or central database.',
  status:
    'Build from source or use a tagged build from GitHub Releases. Enable the public listener on each full node you want to serve pages. Visitors can read incident updates, maintenance and announcements, or subscribe by RSS or Atom. Operators configure checks and pages through the API or admin console.',
  license: 'Apache-2.0 OR MIT',
  /** Public project links for the site, docs and Markdown edition. */
  repoUrl: REPO_URL,
  releasesUrl: `${REPO_URL}/releases`,
  issuesUrl: `${REPO_URL}/issues`,
  packagesUrl: `${REPO_URL}/packages`,
  get projectLinks() {
    return [
      { label: 'Source on GitHub', href: this.repoUrl },
      { label: 'Releases', href: this.releasesUrl },
      { label: 'Packages', href: this.packagesUrl },
      { label: 'Issues', href: this.issuesUrl },
    ];
  },

  /** The blockquote at the top of /llms.txt. */
  get llmsDescription() {
    return `${this.description} ${this.status}`;
  },
  /** Extra paragraphs in /llms.txt (no headings allowed by the plugin). */
  llmsDetails: [
    'How to read this site as an agent:',
    '',
    '- Every page has a Markdown version: append `.md` to its URL (`/docs/architecture/overview/` → `/docs/architecture/overview.md`; the landing page is `/index.md`). Each HTML page also links to it with `<link rel="alternate" type="text/markdown">`.',
    '- The HTTP API is described by an OpenAPI 3.1 document at `/openapi.json`; the rendered reference is under `/docs/api/`.',
    '- `/llms-full.txt` holds all the docs in one file; `/llms-small.txt` is a shorter version.',
    '- Architecture decision records (ADRs) under `/docs/adr/` explain why the system is built the way it is.',
  ].join('\n'),
};
