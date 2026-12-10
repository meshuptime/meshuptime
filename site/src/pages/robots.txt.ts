import type { APIRoute } from 'astro';

/** Everything is public and meant to be read, by people and by agents. */
export const GET: APIRoute = ({ site }) =>
  new Response(
    [
      '# Agents: start at /llms.txt. Every page has a Markdown version at its URL + ".md".',
      'User-agent: *',
      'Allow: /',
      '',
      `Sitemap: ${new URL('sitemap-index.xml', site).href}`,
      '',
    ].join('\n'),
    { headers: { 'Content-Type': 'text/plain; charset=utf-8' } },
  );
