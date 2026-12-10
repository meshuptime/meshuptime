/**
 * The site renders the repository's `docs/` folder directly: it is the only copy of the docs.
 *
 * This module is the one place that knows:
 * - which files under `docs/` are published;
 * - how a file path maps to a site route (`docs/adr/README.md` → `/docs/adr/`);
 * - how a page's title and description are derived from plain Markdown, so the files need no frontmatter;
 * - how relative `.md` links are rewritten, so they work both on the forge and on the site.
 */
import { readFileSync } from 'node:fs';
import { dirname, posix, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

/**
 * Absolute path of the repository root. `astro.config.ts` sets `MU_REPO_ROOT` before anything else runs, because
 * once Astro bundles a page `import.meta.url` no longer points at this source file. The fallback serves tools
 * that import this module directly (this file lives in `site/src/lib/`).
 */
export const REPO_ROOT =
  process.env.MU_REPO_ROOT ?? resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
/** Absolute path of the repository's `docs/` folder. */
export const DOCS_ROOT = resolve(REPO_ROOT, 'docs');

/** Glob patterns (relative to `docs/`) for the published pages. Everything else stays internal. */
const PUBLIC_DOC_PAGES = ['index.md', 'admin-console.md', 'development.md', 'project-status.md'];
const PUBLIC_DOC_DIRS = ['guide', 'architecture', 'adr'];
export const PUBLISHED_PATTERNS = [...PUBLIC_DOC_PAGES, ...PUBLIC_DOC_DIRS.map((dir) => `${dir}/**/*.md`)];

/** Top-level docs pages listed in the sidebar's Guide group, each only when its file exists. */
export const GUIDE_PAGES = [{ file: 'admin-console.md', label: 'Admin console' }] as const;

/**
 * Documents at the repository root, published under /docs/project/ when the file exists. They are read in place
 * like docs/, by their own small loader (src/content.config.ts), so the dev server never watches the whole repo.
 */
export const ROOT_DOCS = [
  { file: 'CONTRIBUTING.md', id: 'docs/project/contributing', label: 'Contributing', order: 10 },
  { file: 'SECURITY.md', id: 'docs/project/security', label: 'Security policy', order: 11 },
  { file: 'CHANGELOG.md', id: 'docs/project/changelog', label: 'Changelog', order: 12 },
] as const;

/** Whether a collection entry's filePath (relative to site/) is a document read from the repository. */
export function isRepoDocPath(filePath: string | undefined): boolean {
  if (!filePath) return false;
  return filePath.startsWith('../docs/') || ROOT_DOCS.some((d) => filePath === `../${d.file}`);
}

/** Absolute path of a collection entry's file (its filePath is relative to site/). */
export const absoluteEntryPath = (filePath: string) => resolve(REPO_ROOT, 'site', filePath);

/** Whether an absolute path is a published root document. */
export const isRootDoc = (absPath: string) => ROOT_DOCS.some((d) => resolve(REPO_ROOT, d.file) === absPath);

/** Route prefix for every docs page. */
export const DOCS_PREFIX = 'docs';

/** The site's own address: absolute links in llms.txt, the Markdown pages, the sitemap and canonical URLs. */
export const SITE_URL = (process.env.SITE_URL || 'https://www.meshuptime.dev').replace(/\/+$/, '');
/** GitHub repository for links to files outside the published documentation. */
export const REPO_URL = (process.env.REPO_URL || 'https://github.com/meshuptime/meshuptime').replace(/\/+$/, '');
/** Branch used for repository links. */
export const REPO_BRANCH = process.env.REPO_BRANCH || 'main';

const toPosix = (p: string) => p.split(sep).join('/');

/** Whether a path relative to `docs/` is a published page. Mirrors {@link PUBLISHED_PATTERNS}. */
export function isPublished(relPath: string): boolean {
  const p = toPosix(relPath);
  if (!p.endsWith('.md') || p.startsWith('../')) return false;
  return PUBLIC_DOC_PAGES.includes(p) || PUBLIC_DOC_DIRS.some((dir) => p.startsWith(`${dir}/`));
}

/**
 * Collection id (and route, without slashes) for a path relative to `docs/`.
 * `index.md` → `docs`; `adr/README.md` → `docs/adr`; `architecture/overview.md` → `docs/architecture/overview`.
 */
export function docIdFromPath(relPath: string): string {
  const segments = toPosix(relPath)
    .replace(/\.md$/, '')
    .split('/')
    .filter((s) => s !== 'index' && s !== 'README');
  return [DOCS_PREFIX, ...segments].join('/');
}

/** Site route for a collection id: `docs/adr` → `/docs/adr/`. */
export const routeForId = (id: string) => `/${id}/`;
/** Markdown twin for a collection id: `docs/adr` → `/docs/adr.md`. */
export const markdownRouteForId = (id: string) => `/${id}.md`;

/** Markdown twin of an HTML route: `/docs/adr/` → `/docs/adr.md`, `/` → `/index.md`. */
export function markdownRouteForPath(pathname: string): string {
  const trimmed = pathname.replace(/\/+$/, '');
  return trimmed === '' ? '/index.md' : `${trimmed}.md`;
}

// ---------------------------------------------------------------------------------------------------
// Titles and descriptions from plain Markdown
// ---------------------------------------------------------------------------------------------------

/** Strip inline Markdown (code, emphasis, links) down to plain text. */
function plainText(md: string): string {
  return md
    .replace(/`([^`]*)`/g, '$1')
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/(\*\*|__|\*|_)(\S(?:.*?\S)?)\1/g, '$2')
    .replace(/<[^>]+>/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

/** Remove a leading YAML frontmatter block. */
function stripFrontmatter(source: string): string {
  return source.replace(/^﻿?---\r?\n[\s\S]*?\r?\n---\r?\n?/, '');
}

/** The first `# H1` of a Markdown document, as plain text. */
export function firstHeading(source: string): string | undefined {
  const body = stripFrontmatter(source);
  let inFence = false;
  for (const line of body.split(/\r?\n/)) {
    if (/^\s*(```|~~~)/.test(line)) inFence = !inFence;
    if (inFence) continue;
    const m = /^#\s+(.+?)\s*#*\s*$/.exec(line);
    if (m) return plainText(m[1]!);
  }
  return undefined;
}

/** The first prose paragraph after the H1, as plain text, shortened to a meta-description length. */
export function firstParagraph(source: string, max = 200): string | undefined {
  const lines = stripFrontmatter(source).split(/\r?\n/);
  const para: string[] = [];
  let inFence = false;
  let seenHeading = false;
  for (const line of lines) {
    if (/^\s*(```|~~~)/.test(line)) {
      inFence = !inFence;
      if (para.length) break;
      continue;
    }
    if (inFence) continue;
    if (/^#\s/.test(line)) {
      seenHeading = true;
      continue;
    }
    if (!seenHeading) continue;
    // Stop at the first block that is not a plain paragraph.
    if (/^\s*$/.test(line)) {
      if (para.length) break;
      continue;
    }
    if (/^(#{2,}\s|\s*[-*+]\s|\s*\d+\.\s|\s*\||\s*>|\s*<)/.test(line)) {
      if (para.length) break;
      continue;
    }
    para.push(line);
  }
  if (!para.length) return undefined;
  const text = plainText(para.join(' '));
  if (text.length <= max) return text;
  const cut = text.slice(0, max);
  const sentence = cut.lastIndexOf('. ');
  return (sentence > max * 0.5 ? cut.slice(0, sentence + 1) : cut.replace(/\s+\S*$/, '') + '…').trim();
}

/** Sidebar label for an ADR title: `ADR-0004: CRDT write discipline — every …` → `0004 · CRDT write discipline`. */
export function adrSidebarLabel(title: string): string | undefined {
  const m = /^ADR-(\d+):\s*(.+)$/.exec(title);
  if (!m) return undefined;
  const short = m[2]!.split(/\s+—\s+|;\s+/)[0]!.trim();
  return `${m[1]} · ${short}`;
}

/**
 * Frontmatter defaults derived from a file's Markdown. Explicit frontmatter always wins, so a page can still
 * set its own `title`, `description` or `sidebar`.
 */
export function derivedData(absPath: string, data: Record<string, unknown>): Record<string, unknown> {
  const source = readFileSync(absPath, 'utf8');
  const out: Record<string, unknown> = { ...data };
  const title = typeof data.title === 'string' ? data.title : firstHeading(source);
  if (title !== undefined) out.title = title;
  if (data.description === undefined) {
    const description = firstParagraph(source);
    if (description) out.description = description;
  }
  const rel = toPosix(relative(DOCS_ROOT, absPath));
  if (data.sidebar === undefined && title) {
    if (rel === 'adr/README.md') out.sidebar = { label: 'All decisions', order: 0 };
    else if (rel === 'architecture/overview.md') out.sidebar = { order: 0 };
    else if (rel.startsWith('adr/')) {
      const label = adrSidebarLabel(title);
      if (label) out.sidebar = { label };
    }
  }
  return out;
}

// ---------------------------------------------------------------------------------------------------
// Links
// ---------------------------------------------------------------------------------------------------

/** Repository files the site publishes under its own routes (repo-relative path → route per mode). */
const SITE_FILES: Record<string, { html: string; markdown: string }> = {
  'openapi/openapi.json': { html: '/docs/api/', markdown: '/openapi.json' },
};

const EXTERNAL = /^(?:[a-z][a-z0-9+.-]*:|\/\/|#|\/)/i;

/**
 * Rewrite a link found in the Markdown file `fromAbsPath`.
 *
 * - A relative link to a published page becomes its site route (`mode: 'html'`) or its absolute Markdown twin
 *   (`mode: 'markdown'`, for agents), keeping any `#anchor`.
 * - A relative link to a repository file the site publishes (the OpenAPI document) goes to its site route.
 * - A relative link to any other file in the repository goes to the repository when `REPO_URL` is set.
 * - Everything else (absolute URLs, anchors, root-relative paths) is returned unchanged.
 */
export function rewriteDocLink(
  url: string,
  fromAbsPath: string,
  mode: 'html' | 'markdown',
  site?: URL,
): string {
  if (!url || EXTERNAL.test(url)) return url;
  const hashIndex = url.indexOf('#');
  const rawPath = hashIndex === -1 ? url : url.slice(0, hashIndex);
  const hash = hashIndex === -1 ? '' : url.slice(hashIndex);
  if (!rawPath) return url;

  let target: string;
  try {
    target = resolve(dirname(fromAbsPath), decodeURI(rawPath));
  } catch {
    return url;
  }
  const relToDocs = toPosix(relative(DOCS_ROOT, target));
  if (isPublished(relToDocs)) {
    const id = docIdFromPath(relToDocs);
    if (mode === 'html') return routeForId(id) + hash;
    const md = markdownRouteForId(id);
    return (site ? new URL(md, site).href : md) + hash;
  }

  const relToRepo = toPosix(relative(REPO_ROOT, target));
  const rootDoc = ROOT_DOCS.find((d) => d.file === relToRepo);
  if (rootDoc) {
    if (mode === 'html') return routeForId(rootDoc.id) + hash;
    const md = markdownRouteForId(rootDoc.id);
    return (site ? new URL(md, site).href : md) + hash;
  }
  const published = SITE_FILES[relToRepo];
  if (published) {
    const route = published[mode];
    return (mode === 'markdown' && site ? new URL(route, site).href : route) + hash;
  }
  if (REPO_URL && !relToRepo.startsWith('../')) {
    const kind = /\.[a-z0-9]+$/i.test(relToRepo) ? 'blob' : 'tree';
    return `${REPO_URL}/${kind}/${REPO_BRANCH}/${posix.normalize(relToRepo)}${hash}`;
  }
  return url;
}

/**
 * Rewrite every relative link in a Markdown string (inline `[x](y)` and reference definitions `[x]: y`),
 * leaving fenced code blocks alone. Used for the Markdown twins served to agents.
 */
export function rewriteMarkdownLinks(markdown: string, fromAbsPath: string, site?: URL): string {
  const parts = markdown.split(/(^(?:```|~~~)[\s\S]*?^(?:```|~~~)[^\n]*$)/m);
  return parts
    .map((part, i) => {
      if (i % 2 === 1) return part; // fenced code
      return part
        .replace(/(\]\()(<[^>]+>|[^)\s]+)((?:\s+"[^"]*")?\))/g, (_m, open: string, href: string, close: string) => {
          const bare = href.startsWith('<') ? href.slice(1, -1) : href;
          return open + rewriteDocLink(bare, fromAbsPath, 'markdown', site) + close;
        })
        .replace(/^(\s{0,3}\[[^\]]+\]:\s*)(\S+)/gm, (_m, def: string, href: string) => {
          return def + rewriteDocLink(href, fromAbsPath, 'markdown', site);
        });
    })
    .join('');
}

/** Remove the document's leading `# H1` (the site renders the title itself). */
export function stripLeadingH1(markdown: string): string {
  return markdown.replace(/^\s*#\s+[^\n]*\n+/, '');
}
