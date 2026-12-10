import { defineCollection } from 'astro:content';
import { glob } from 'astro/loaders';
import type { Loader } from 'astro/loaders';
import { docsSchema } from '@astrojs/starlight/schema';
import { existsSync, readFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { DOCS_ROOT, PUBLISHED_PATTERNS, REPO_ROOT, ROOT_DOCS, derivedData, docIdFromPath } from './lib/docs';

/**
 * Starlight's `docsLoader()` always reads `src/content/docs/`. The docs live in the repository's `docs/` folder
 * instead (one copy, readable on the forge), so this is the same `glob()` loader pointed at `../docs`, with:
 * - only the published pages and directories listed in `PUBLISHED_PATTERNS`;
 * - ids under `docs/` so pages are served at `/docs/…`, and `README.md` treated as a folder index;
 * - `title`, `description` and ADR sidebar labels derived from the Markdown when there is no frontmatter.
 */
function repoDocsLoader(): Loader {
  const inner = glob({
    base: DOCS_ROOT,
    pattern: PUBLISHED_PATTERNS,
    generateId: ({ entry }) => docIdFromPath(entry),
  });
  return {
    name: 'meshuptime-repo-docs',
    load: async (context) => {
      // the glob pass first: it deletes every entry it did not load itself, the root documents included
      await inner.load({
        ...context,
        // parseData is generic over the collection's data type; the wrapper only adds defaults to `data`
        parseData: ((props) =>
          context.parseData({
            ...props,
            data: props.filePath ? derivedData(props.filePath, props.data) : props.data,
          })) as typeof context.parseData,
      });
      await loadRootDocs(context);
    },
  };
}

/** CONTRIBUTING.md, SECURITY.md and CHANGELOG.md from the repository root, each only when it exists. */
async function loadRootDocs(context: Parameters<Loader['load']>[0]) {
  const siteRoot = fileURLToPath(context.config.root);
  const loadOne = async (doc: (typeof ROOT_DOCS)[number]) => {
    const abs = resolve(REPO_ROOT, doc.file);
    if (!existsSync(abs)) {
      context.store.delete(doc.id);
      return;
    }
    const body = readFileSync(abs, 'utf8');
    const data = await context.parseData({
      id: doc.id,
      data: derivedData(abs, { sidebar: { label: doc.label, order: doc.order } }),
      filePath: abs,
    });
    context.store.set({
      id: doc.id,
      data,
      body,
      filePath: relative(siteRoot, abs),
      digest: context.generateDigest(body),
      rendered: await context.renderMarkdown(body, { fileURL: pathToFileURL(abs) }),
    });
  };
  for (const doc of ROOT_DOCS) await loadOne(doc);
  // in dev, watch only these three files (never the whole repository, which holds target/)
  for (const doc of ROOT_DOCS) context.watcher?.add(resolve(REPO_ROOT, doc.file));
  context.watcher?.on('all', (_event, path) => {
    const doc = ROOT_DOCS.find((d) => resolve(REPO_ROOT, d.file) === path);
    if (doc) void loadOne(doc);
  });
}

export const collections = {
  docs: defineCollection({ loader: repoDocsLoader(), schema: docsSchema() }),
};
