export const VERSION = '0.1.16';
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
export const LINUX_SHA256_X86_64 = '414944ed5394a688aa5eba548658e9c6e64e5960003ac5b897c5ded1a60dabab';
export const LINUX_SHA256_AARCH64 = '923ff13391b9ddf5c9f9331316a8a6c428adc0fbec719e133111832869570ee5';
/** The DMG's SHA-256 and the Ed25519 signature the app checks before installing it (scripts/sign-update.sh). */
export const DMG_SHA256 = '60d9e749d5d96e7bf8873d8bcece5998e3150fb9fe92c46a8911cf614e9a1c28';
export const DMG_SIGNATURE = 'KPh6tBOR5oLUrh0x4VjPHUYrysBFgqk4NPr2/62BO6tmRQ+hReczU092MqjcQQBM+bM18m/HIKHqoq+CmjIoBA==';
