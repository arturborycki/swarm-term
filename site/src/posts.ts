/** Blog posts, newest first: listed on /blog/, in the sitemap and in llms.txt. */
export const POSTS = [
  {
    href: '/blog/coding-agents/',
    title: 'Running several coding agents, and keeping up',
    date: '2026-12-16',
    summary:
      'A worktree for each task, one board that shows who needs you, your tests before your eyes, and a queue for the rest: how to run Claude Code, Codex and others side by side in Swarm without losing track.',
  },
  {
    href: '/blog/why-lua/',
    title: 'Why Swarm speaks Lua',
    date: '2026-12-16',
    summary:
      'A settings file can say what a key does, but not what should happen next. Why Swarm uses Lua for both, and what it makes possible: your own commands, tests on every save, and a panel that watches your coding agents.',
  },
];

/** `2026-12-16` as `16 December 2026`. */
export const longDate = (date: string) =>
  new Date(`${date}T12:00:00Z`).toLocaleDateString('en-GB', { day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' });
