export const VERSION = '0.1.17';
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
export const LINUX_SHA256_X86_64 = '7b546b9438e4a6e84b1c8e0359707a82a1643912c5bab5ba4a914225a89bc951';
export const LINUX_SHA256_AARCH64 = 'c1743bf754fb09748732173aa8e8ba80a3ae8b903f336b0c4d0fa3362225585f';
/** The DMG's SHA-256 and the Ed25519 signature the app checks before installing it (scripts/sign-update.sh). */
export const DMG_SHA256 = '6e89efc33652d0652eb63016c21bf1de957be28efde8394a3502efc8f8b9f5b4';
export const DMG_SIGNATURE = '98CBUjnDOffBNfYFDDwEnFknU/6+iz0V0d78Xdbe+099P4QTIPtz45VjsrWYA5gRjrb8Q8FpPiu9OYjCtBuLDA==';
