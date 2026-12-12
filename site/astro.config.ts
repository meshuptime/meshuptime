import { fileURLToPath } from 'node:url';
// Read by src/lib/docs.ts when pages are prerendered: bundled code cannot locate the repo from import.meta.url.
process.env.MU_REPO_ROOT ??= fileURLToPath(new URL('..', import.meta.url)).replace(/\/$/, '');
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import { satteri } from '@astrojs/markdown-satteri';
import starlightOpenAPI, { openAPISidebarGroups } from 'starlight-openapi';
import starlightLlmsTxt from 'starlight-llms-txt';
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';
import { docsMarkdownPlugin } from './src/lib/markdown-plugins';
import { DOCS_ROOT, GUIDE_PAGES, REPO_ROOT, ROOT_DOCS, SITE_URL, docIdFromPath } from './src/lib/docs';
import { site as siteCopy } from './src/data/site';

// The public URL. Needed for the sitemap, canonical links and the absolute links in llms.txt.
// SITE_URL supplies the canonical origin for documentation and feeds.

export default defineConfig({
  site: SITE_URL,
  trailingSlash: 'ignore',
  markdown: {
    processor: satteri({ mdastPlugins: [docsMarkdownPlugin] }),
  },
  integrations: [
    starlight({
      title: 'meshuptime',
      description: siteCopy.description,
      favicon: '/favicon.svg',
      social: [{ icon: 'github', label: 'GitHub', href: siteCopy.repoUrl }],
      customCss: ['./src/styles/fonts.css', './src/styles/theme.css'],
      // The docs are read from the repository's docs/ folder; run Starlight's Markdown features on it too.
      // Starlight's Markdown features (asides, heading anchors) for everything read from the repository: docs/ and
      // the root documents. processedDirs matches directory prefixes, so the repository root covers both.
      markdown: { processedDirs: ['..'] },
      routeMiddleware: './src/starlightRouteData.ts',
      components: {
        PageTitle: './src/components/PageTitle.astro',
        SiteTitle: './src/components/SiteTitle.astro',
      },
      head: [
        { tag: 'link', attrs: { rel: 'alternate', type: 'text/plain', title: 'llms.txt', href: '/llms.txt' } },
      ],
      // autogenerate matches each entry's file path relative to src/content/docs; the docs live in ../docs, so the
      // directories are written as Starlight sees them from there.
      sidebar: [
        {
          label: 'Guide',
          items: [
            { label: 'Overview', slug: 'docs' },
            { autogenerate: { directory: '../docs/guide' } },
            ...GUIDE_PAGES.filter((p) => existsSync(resolve(DOCS_ROOT, p.file))).map((p) => ({ label: p.label, slug: docIdFromPath(p.file) })),
          ],
        },
        ...openAPISidebarGroups,
        { label: 'Architecture', items: [{ autogenerate: { directory: '../docs/architecture' } }] },
        { label: 'Decisions (ADRs)', collapsed: true, items: [{ autogenerate: { directory: '../docs/adr' } }] },
        {
          label: 'Project',
          items: [
            { label: 'Status', slug: 'docs/project-status' },
            { label: 'Developer guide', slug: 'docs/development' },
            // CONTRIBUTING.md, SECURITY.md and CHANGELOG.md from the repository root, when they exist
            ...ROOT_DOCS.filter((d) => existsSync(resolve(REPO_ROOT, d.file))).map((d) => ({ label: d.label, slug: d.id })),
          ],
        },
      ],
      plugins: [
        starlightOpenAPI([
          {
            base: 'docs/api',
            schema: '../openapi/openapi.json',
            sidebar: { label: 'API reference', collapsed: true },
          },
        ]),
        starlightLlmsTxt({
          projectName: 'meshuptime',
          description: siteCopy.llmsDescription,
          details: siteCopy.llmsDetails,
          optionalLinks: [
            { label: 'Landing page (Markdown)', url: `${SITE_URL}/index.md`, description: 'What meshuptime is, how it compares, and what is built today' },
            { label: 'Compare monitoring and status pages', url: `${SITE_URL}/compare.md`, description: 'Check locations, page hosts, dependencies and primary sources by use case' },
            { label: 'OpenAPI 3.1 specification', url: `${SITE_URL}/openapi.json`, description: 'The full HTTP API as served by every node' },
            { label: 'Project status', url: `${SITE_URL}/docs/project-status.md`, description: 'Supported features, release artifacts and verification' },
            { label: 'Source on GitHub', url: siteCopy.repoUrl, description: 'Source code, issues and contributions' },
            { label: 'GitHub Releases', url: siteCopy.releasesUrl, description: 'Tagged releases and Helm charts' },
          ],
          customSets: [
            { label: 'Guide', paths: ['docs', 'docs/guide/**'], description: 'introduction, quick start and core concepts' },
            { label: 'Architecture', paths: ['docs/architecture/**'], description: 'how the system is built: replication, consistency, data model, security, transport' },
            { label: 'Decisions', paths: ['docs/adr', 'docs/adr/**'], description: 'architecture decision records (ADRs)' },
            { label: 'Project', paths: ['docs/project-status', 'docs/development', 'docs/project/**'], description: 'status, developer guide, contributing, security policy and changelog' },
          ],
          promote: ['docs', 'docs/guide/introduction', 'docs/guide/**', 'docs/architecture/overview'],
          demote: ['docs/adr/**', 'docs/development'],
          // Heading anchor icons become "[#](#…)" links that mean nothing outside the page.
          customSelectors: { all: ['.sl-anchor-link'] },
        }),
      ],
    }),
  ],
});
