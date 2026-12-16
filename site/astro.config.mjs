// @ts-check
import { defineConfig } from 'astro/config';

export default defineConfig({
  site: 'https://swarm-term.com',
  trailingSlash: 'ignore',
  // docs/LUA.md, shown at /docs/lua/. Its code blocks are dark in both themes, like pre.term.
  markdown: { shikiConfig: { theme: 'github-dark-default' } },
});
