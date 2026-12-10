# meshuptime website

The marketing page and the published docs, built with [Astro](https://astro.build) and
[Starlight](https://starlight.astro.build) into a static `dist/` that any host can serve.

Published at [www.meshuptime.dev](https://www.meshuptime.dev/).

```sh
pnpm install
pnpm dev        # http://localhost:4321
pnpm check      # type check
pnpm build      # dist/, then a check of every internal link (fails on a broken one)
```

## Where things come from

- **Docs: the repository's `docs/` folder, read in place.** There is no copy under `site/`. Published:
  `docs/index.md`, `admin-console.md`, `guide/`, `architecture/`, `adr/`, `development.md` and `project-status.md`
  (`src/lib/docs.ts`, `PUBLISHED_PATTERNS`).
  - Write plain Markdown that reads well on the forge: the page title is the file's first `# H1`, the
    description its first paragraph. Frontmatter is optional and wins when present (for example
    `sidebar: { order: 2 }`, as in `docs/guide/`).
  - Link with relative `.md` paths (`[ADR-0007](../adr/0007-membership-and-liveness.md)`): the site rewrites
    them to its routes, and the forge follows them as they are.
  - A new file under `docs/architecture/` or `docs/adr/` appears in the sidebar by itself.
- **Root documents:** `CONTRIBUTING.md`, `SECURITY.md` and `CHANGELOG.md` at the repository root are published
  under `/docs/project/` (sidebar: Project) when they exist, also read in place (`ROOT_DOCS` in `src/lib/docs.ts`;
  add a file there to publish another). Links to them from `docs/` are rewritten like any other.
- **API reference:** `../openapi/openapi.json`, rendered under `/docs/api/` (starlight-openapi) and served as-is
  at `/openapi.json`.
- **Landing page:** `src/pages/index.astro`, words in `src/data/home.ts`. It is built on the design kit in
  `public/assets/` (plain CSS and JS, not Starlight).
- **Comparison:** `src/data/comparison.ts` defines the six `featureRows` in the homepage checklist and
  the detailed `/compare/` use-case groups. HTML and Markdown share the same marks, qualifications and sources.
  Re-check the sources and update `checkedOn` when changing a claim. A probe location is not necessarily a page host.

## For agents

| URL | What |
|---|---|
| `/llms.txt` | Index for LLMs, with `/llms-full.txt`, `/llms-small.txt` and per-section sets under `/_llms-txt/` |
| `<any page>.md` | The page as Markdown (`/docs/architecture/overview/` → `/docs/architecture/overview.md`; `/index.md`) |
| `/openapi.json` | The OpenAPI 3.1 document |
| `/robots.txt`, `/sitemap-index.xml` | Everything is allowed |

Every HTML page links its Markdown version with `<link rel="alternate" type="text/markdown">`, and docs pages
have "Copy as Markdown" and "View Markdown" under the title.

## Settings

| Variable | Default | Used for |
|---|---|---|
| `SITE_URL` | `https://www.meshuptime.dev` | Absolute links in llms.txt, the Markdown pages, the sitemap and canonical URLs |
| `REPO_URL` | `https://github.com/meshuptime/meshuptime` | Links from docs to repository files (`…/blob/main/<path>`) |
| `REPO_BRANCH` | `main` | The branch in those links |

The [Pages workflow](../.github/workflows/pages.yml) publishes `site/dist/` from `main` after
GitHub Pages is configured for Actions and `www.meshuptime.dev`. Run it manually for the first
deployment after enabling Pages. CI type-checks the site and checks links on pull requests.

`pnpm build` runs `astro build --force`, which drops Astro's content cache: titles, descriptions and sidebar
labels are derived in `src/lib/docs.ts`, and a cached build would keep the old ones after that file changes.
