/** The landing page as Markdown, for agents. Same words as src/pages/index.astro (src/data/home.ts). */
import type { APIRoute } from 'astro';
import { home } from '../data/home';
import { site as siteCopy } from '../data/site';
import { checkedDate, featureGuide } from '../data/comparison';
import { featureMatrix } from '../lib/comparison-md';

export const GET: APIRoute = ({ site }) => {
  const abs = (href: string) => (href.startsWith('/') ? new URL(href, site).href : href.startsWith('#') ? href : href);
  const link = (item: { label: string; href: string }) => `[${item.label}](${abs(item.href)})`;
  const md = [
    `# ${home.hero.h1}`,
    '',
    `> ${siteCopy.description}`,
    '',
    home.hero.lead,
    '',
    `**Status:** ${siteCopy.status}`,
    '',
    `${link(home.cta)} · [Documentation](${abs('/docs/')}) · [API reference](${abs('/docs/api/')}) · [llms.txt](${abs('/llms.txt')})`,
    '',
    siteCopy.projectLinks.map(link).join(' · '),
    '',
    `## ${home.mesh.h2}`,
    '',
    home.mesh.text,
    '',
    home.mesh.example,
    '',
    `[${home.mesh.link.label}](${abs(home.mesh.link.href)})`,
    '',
    `## ${home.statement.h2}`,
    '',
    home.statement.text,
    '',
    `## ${home.features.h2}`,
    '',
    ...home.features.cards.map((c) => `- **${c.title}.** ${c.text}`),
    '',
    `## ${featureGuide.title}`,
    '',
    featureGuide.intro,
    '',
    featureMatrix(site),
    '',
    `Sources checked ${checkedDate}. [${home.compare.link.label}](${abs('/compare.md')})`,
    '',
    `## ${home.agents.h2}`,
    '',
    home.agents.text,
    '',
    ...home.agents.facts.map((f) => `- ${f}`),
    '',
    `## ${home.faq.h2}`,
    '',
    ...home.faq.items.flatMap((i) => [`### ${i.q}`, '', i.link ? `${link(i.link)} ${i.a}` : i.a, '']),
    `## ${home.close.h2}`,
    '',
    `${home.close.line} [${home.cta.label}](${abs(home.cta.href)}).`,
    '',
    `Licence: ${siteCopy.license.replace(' OR ', ' or ')}, at your option.`,
    '',
  ].join('\n');
  return new Response(md, { headers: { 'Content-Type': 'text/markdown; charset=utf-8' } });
};
