/**
 * Sätteri (Astro's Markdown pipeline) plugins for pages read from the repository's `docs/` folder.
 *
 * 1. Drop the leading `# H1`: the files keep their H1 so they read well on the forge, and the site renders the
 *    title (derived from that same H1) itself.
 * 2. Rewrite relative `.md` links to site routes, so `[ADR-0004](0004-crdt-write-discipline.md)` works in both places.
 */
import type { SatteriProcessorOptions } from '@astrojs/markdown-satteri';
import { fileURLToPath } from 'node:url';
import { DOCS_ROOT, isRootDoc, rewriteDocLink } from './docs';

/** One entry of Sätteri's mdastPlugins (satteri itself is not a direct dependency). */
type MdastPluginEntry = NonNullable<SatteriProcessorOptions['mdastPlugins']>[number];

const isDocsFile = (fileURL: URL | undefined) => {
  if (!fileURL) return false;
  const path = fileURLToPath(fileURL);
  return path.startsWith(DOCS_ROOT + '/') || isRootDoc(path);
};

export const docsMarkdownPlugin: MdastPluginEntry = ({ fileURL }) => {
  if (!isDocsFile(fileURL)) return null;
  const from = fileURLToPath(fileURL!);
  let removedTitle = false;
  return {
    name: 'meshuptime-docs',
    heading(node, ctx) {
      if (removedTitle || node.depth !== 1) return;
      const parent = ctx.parent(node);
      const index = ctx.indexOf(node);
      if (parent?.type !== 'root' || index === undefined) return;
      const before = parent.children.slice(0, index);
      if (before.every((n) => n.type === 'yaml' || n.type === 'toml' || n.type === 'html')) {
        removedTitle = true;
        ctx.removeNode(node);
      }
    },
    link(node, ctx) {
      const url = rewriteDocLink(node.url, from, 'html');
      if (url !== node.url) ctx.setProperty(node, 'url', url);
    },
    definition(node, ctx) {
      const url = rewriteDocLink(node.url, from, 'html');
      if (url !== node.url) ctx.setProperty(node, 'url', url);
    },
  };
};
