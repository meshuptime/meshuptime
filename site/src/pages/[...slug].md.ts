/**
 * The Markdown version of every docs page, for agents: `/docs/architecture/overview/` → `/docs/architecture/overview.md`.
 * The body is the file from the repository's docs/ folder, with relative links made absolute (to other `.md` pages).
 */
import type { APIRoute, GetStaticPaths, InferGetStaticPropsType } from 'astro';
import { getCollection } from 'astro:content';
import { absoluteEntryPath, isRepoDocPath, rewriteMarkdownLinks } from '../lib/docs';

export const getStaticPaths = (async () => {
  const docs = await getCollection('docs', (entry) => isRepoDocPath(entry.filePath));
  return docs.map((entry) => ({ params: { slug: entry.id }, props: { entry } }));
}) satisfies GetStaticPaths;

type Props = InferGetStaticPropsType<typeof getStaticPaths>;

export const GET: APIRoute<Props> = ({ props: { entry }, site }) => {
  const absPath = absoluteEntryPath(entry.filePath!);
  let body = rewriteMarkdownLinks(entry.body ?? '', absPath, site).trim();
  if (!/^#\s/.test(body)) body = `# ${entry.data.title}\n\n${body}`;
  return new Response(body + '\n', { headers: { 'Content-Type': 'text/markdown; charset=utf-8' } });
};
