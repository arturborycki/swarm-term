export const VERSION = '0.2.1';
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
export const LINUX_SHA256_X86_64 = 'bec9432f7d5426e6a2b6ae6f8311f519e23da719035cc56ac0b8d11e8b23695e';
export const LINUX_SHA256_AARCH64 = 'bd43f3917ca90dcf427bdc028f50f60c71b6ce35ff6f03b3db3b57132ebdb4aa';
/** The DMG's SHA-256 and the Ed25519 signature the app checks before installing it (scripts/sign-update.sh). */
export const DMG_SHA256 = 'e125c2e38443d46b56bf43b51bccd31ed9806edc412154a7df7c9368b7532a7b';
export const DMG_SIGNATURE = '4fhL5NsY7+dVKil88qVohL1j1gpyhkeFq2kfQAyL8lxKPAfCDYdkzKUEb8pF84Pe1GxKhyk1Ih7uy2Nl3ZloDQ==';
/** Swarm for iPad on the App Store, where it's called SwarmTerm. Empty means the pages say it's coming. */
export const IPAD_APP_STORE = 'https://apps.apple.com/app/swarmterm/id6848815615';
/** When the iPad app came out, for the post and the home page's "What's new". */
export const IPAD_DATE = '2026-12-19';
