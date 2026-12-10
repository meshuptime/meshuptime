/** The OpenAPI 3.1 document every node serves, published as-is from openapi/openapi.json. */
import type { APIRoute } from 'astro';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { REPO_ROOT } from '../lib/docs';

export const GET: APIRoute = () =>
  new Response(readFileSync(resolve(REPO_ROOT, 'openapi/openapi.json')), {
    headers: { 'Content-Type': 'application/json; charset=utf-8' },
  });
