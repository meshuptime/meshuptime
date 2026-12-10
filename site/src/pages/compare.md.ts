/** The comparison with its sources, as Markdown (src/data/comparison.ts). */
import type { APIRoute } from 'astro';
import { checkedDate, comparison, featureGuide, groups, related } from '../data/comparison';
import { comparisonTable, featureMatrix } from '../lib/comparison-md';

export const GET: APIRoute = ({ site }) => {
  const link = (s: { label: string; url: string }) => `[${s.label}](${new URL(s.url, site).href})`;
  const md = [
    `# ${comparison.title}`, '', comparison.intro, '', comparison.tradeoff, '',
    `Sources checked ${checkedDate}. ${comparison.method}`, '',
    `## ${featureGuide.title}`, '', featureGuide.intro, '', featureMatrix(site), '', featureGuide.scope, '',
    ...groups.flatMap((group) => [
      `## ${group.title}`, '', group.intro, '', comparisonTable(group.projects), '',
      ...group.projects.flatMap((p) => [
        `### ${p.name}`, '', p.note, '', `Sources: ${p.sources.map(link).join(' · ')}`, '',
      ]),
    ]),
    '## Related projects', '',
    ...related.map((p) => `- [${p.name}](${p.url}): ${p.why}.`), '',
  ].join('\n');
  return new Response(md, { headers: { 'Content-Type': 'text/markdown; charset=utf-8' } });
};
