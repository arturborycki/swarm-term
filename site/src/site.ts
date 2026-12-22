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
export const LINUX_SHA256_X86_64 = '1dbf294cc6beb96b996c776a48de62820457316c812eaeae08db670e0c43c8fc';
export const LINUX_SHA256_AARCH64 = '97ce5dc6755a83859f512637796b78122d58e5a34da0cd72700e2667ad8c7b44';
/** The DMG's SHA-256 and the Ed25519 signature the app checks before installing it (scripts/sign-update.sh). */
export const DMG_SHA256 = 'b1b1398fcc06dd51371889b425fecd48185cbf51aef1e42952e9385139f1e368';
export const DMG_SIGNATURE = 'Rnkz13yNd+Cg99ePgN4Rdt0PbKrPj5Cehbjwjx73vchAgSjGxC9DUcpcD6b4lgKS86AswDd3/m8va78LMmyrAg==';
/** Swarm for iPad on the App Store, where it's called SwarmTerm. Empty means the pages say it's coming. */
export const IPAD_APP_STORE = 'https://apps.apple.com/app/swarmterm/id6848815615';
/** When the iPad app came out, for the post and the home page's "What's new". */
export const IPAD_DATE = '2026-12-19';
