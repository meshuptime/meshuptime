#!/usr/bin/env node
/**
 * Post-build link check over the static output (default: dist/).
 *
 * Checks every internal link in the built HTML (href and src) and in the Markdown twins (*.md, *.txt): the target
 * file must exist, and a `#fragment` on an HTML target must match an id on that page. External links are not
 * fetched. Exits 1 and lists every broken link.
 *
 * Usage: node scripts/check-links.mjs [distDir]
 */
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { extname, join, relative, resolve } from 'node:path';

const dist = resolve(process.argv[2] ?? 'dist');
const site = new URL(process.env.SITE_URL || 'https://www.meshuptime.dev');

/** @param {string} dir @returns {string[]} */
function walk(dir) {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}

const files = walk(dist);
const idCache = new Map();

/** Ids (and named anchors) declared in an HTML file. */
function idsOf(file) {
  if (!idCache.has(file)) {
    const html = readFileSync(file, 'utf8');
    const ids = new Set([...html.matchAll(/\s(?:id|name)=["']([^"']+)["']/g)].map((m) => m[1]));
    idCache.set(file, ids);
  }
  return idCache.get(file);
}

/** Map a site path to the built file that serves it, or undefined. */
function targetFile(pathname) {
  const p = decodeURIComponent(pathname);
  const candidates = p.endsWith('/')
    ? [join(dist, p, 'index.html')]
    : [join(dist, p), join(dist, p, 'index.html'), join(dist, `${p}.html`)];
  return candidates.find((c) => existsSync(c) && statSync(c).isFile());
}

const broken = [];
let checked = 0;

for (const file of files) {
  const ext = extname(file);
  if (!['.html', '.md', '.txt'].includes(ext)) continue;
  const text = readFileSync(file, 'utf8');
  const pageUrl = new URL('/' + relative(dist, file).split('\\').join('/'), site);

  /** @type {string[]} */
  let links;
  if (ext === '.html') {
    // Skip inline scripts and styles, then collect href/src attribute values.
    const markup = text
      .replace(/<script\b[\s\S]*?<\/script>/gi, '')
      .replace(/<style\b[\s\S]*?<\/style>/gi, '')
      .replace(/<link\b[^>]*rel=["']canonical["'][^>]*>/gi, ''); // the 404 page's canonical names a page that is never built
    links = [...markup.matchAll(/\s(?:href|src)=["']([^"']+)["']/g)].map((m) => m[1]);
  } else {
    // Markdown links and bare site URLs in the agent-facing text files.
    links = [
      ...[...text.matchAll(/\]\((<[^>]+>|[^)\s]+)/g)].map((m) => m[1].replace(/^<|>$/g, '')),
      ...[...text.matchAll(/^\s{0,3}\[[^\]]+\]:\s*(\S+)/gm)].map((m) => m[1]),
    ];
  }

  for (const raw of links) {
    if (/^(?:mailto:|tel:|javascript:|data:)/i.test(raw)) continue;
    let url;
    try {
      url = new URL(raw.replaceAll('&amp;', '&'), pageUrl);
    } catch {
      broken.push({ file, link: raw, reason: 'unparsable' });
      continue;
    }
    if (url.origin !== site.origin) continue; // external: not fetched
    if (ext !== '.html' && raw.startsWith('#')) continue; // an anchor inside the same Markdown document
    // In text files, relative paths are not resolvable by readers: only absolute site URLs and in-document #anchors.
    if (ext !== '.html' && !/^[a-z]+:/i.test(raw) && !raw.startsWith('/') && !raw.startsWith('#')) {
      broken.push({ file, link: raw, reason: 'relative link in a text file' });
      continue;
    }
    checked++;
    const target = targetFile(url.pathname);
    if (!target) {
      broken.push({ file, link: raw, reason: 'no such page or file' });
      continue;
    }
    const fragment = url.hash.slice(1);
    if (fragment && target.endsWith('.html') && !idsOf(target).has(decodeURIComponent(fragment))) {
      broken.push({ file, link: raw, reason: `no #${fragment} on the target page` });
    }
  }
}

if (broken.length) {
  console.error(`check-links: ${broken.length} broken link(s) out of ${checked} checked\n`);
  for (const b of broken) console.error(`  ${relative(dist, b.file)}: ${b.link}  (${b.reason})`);
  process.exit(1);
}
console.log(`check-links: ${checked} internal links OK`);
