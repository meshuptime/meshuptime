import { defineRouteMiddleware } from '@astrojs/starlight/route-data';
import { isRepoDocPath, markdownRouteForId } from './lib/docs';

/**
 * Point agents at a machine-readable version of every page:
 * - docs pages (read from the repo's docs/ folder) → their Markdown twin;
 * - API reference pages → the OpenAPI document.
 */
export const onRequest = defineRouteMiddleware((context) => {
  const route = context.locals.starlightRoute;
  const filePath = route.entry.filePath ?? '';

  if (isRepoDocPath(filePath)) {
    const href = markdownRouteForId(route.id);
    context.locals.markdownHref = href;
    route.head.push({ tag: 'link', attrs: { rel: 'alternate', type: 'text/markdown', href } });
  } else if (route.id === 'docs/api' || route.id.startsWith('docs/api/')) {
    route.head.push({
      tag: 'link',
      attrs: { rel: 'alternate', type: 'application/vnd.oai.openapi+json', href: '/openapi.json' },
    });
  }
});
