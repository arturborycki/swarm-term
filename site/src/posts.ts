import { IPAD_DATE } from './site';

/** Blog posts, newest first: listed on /blog/, in the sitemap and in llms.txt. */
export const POSTS = [
  {
    href: '/blog/ipad/',
    title: 'Swarm for iPad: your coding agents, away from the desk',
    date: IPAD_DATE,
    summary:
      'See which of your coding agents needs you, approve or answer it, start new ones and merge their work, from an iPad. Why it works: sessions belong to a daemon on your hosts, and the app only attaches.',
  },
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
