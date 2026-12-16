export const VERSION = '0.1.19';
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
export const LINUX_SHA256_X86_64 = '53c26f250d2a8ce5a3f671fc66634ab2a77a8ad2138123fa9c1bd52a260c0199';
export const LINUX_SHA256_AARCH64 = '43fdbc91e3d9e1f5a54020bac10b9ae487d96be054387f7c83bbb3b14f228e85';
/** The DMG's SHA-256 and the Ed25519 signature the app checks before installing it (scripts/sign-update.sh). */
export const DMG_SHA256 = 'bf4534948e3b5efe7d833d384b3814307f855dbc65d1cfa8a229852e49a2eefb';
export const DMG_SIGNATURE = 'BQeiRqtNnod1bP5NB676jVhJo35CsIau2HR5d4I8W35PFtvvoRjdh1W0IHb01XsGYVgb/o3Pm38nNWGxl4p+Aw==';
