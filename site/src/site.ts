export const VERSION = '0.1.18';
export const REPO = 'https://github.com/arturborycki/swarm-term';
/** The app's source: the Warp fork (AGPL-3.0). */
export const APP_REPO = 'https://github.com/arturborycki/swarm-app';
/** While the repository is private, links into it are shown grayed out instead of leading to a 404. */
export const REPO_PUBLIC = true;
export const RELEASE = `${REPO}/releases/tag/v${VERSION}`;
/** The download link. worker/index.ts counts it, then redirects to the DMG on the GitHub release. */
export const DMG = `https://swarm-term.com/download/Swarm-${VERSION}.dmg`;
/** Linux builds of swarmd, swarm-shim and swarmctl, for installing on a server by hand (scripts/make-linux-tarballs.sh). */
export const linuxTarball = (arch: 'x86_64' | 'aarch64') =>
  `https://swarm-term.com/download/swarmd-${VERSION}-linux-${arch}.tar.gz`;
export const LINUX_SHA256_X86_64 = 'd2afac59fd98d5598e7fa61b88f571860ac3b5c523d1b23e2c946a7f22940ac7';
export const LINUX_SHA256_AARCH64 = '9ae0b6181b5afd55e7ae0734d9061176de83e514ae39af1253f4f771ad31a50c';
/** The DMG's SHA-256 and the Ed25519 signature the app checks before installing it (scripts/sign-update.sh). */
export const DMG_SHA256 = '58296256a5d531c1f325b13e51de4f3ac750dec7441867d46b03130e49037e59';
export const DMG_SIGNATURE = 'eqrvWnXQwMARQfNuv5fzh1TVmtVkEJf4XY/z6uoXDeJjj4jl6NxRKnyrcWGb9CG3a5ciiSwCuMA2mBg+WyhgBw==';
