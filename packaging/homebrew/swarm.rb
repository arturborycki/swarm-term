# Homebrew cask for Swarm, for submitting to homebrew/homebrew-cask once the
# repository meets Homebrew's notability rules. scripts/update-homebrew.sh sets
# `version` and `sha256` after each release.
cask "swarm" do
  version "0.1.16"
  sha256 "60d9e749d5d96e7bf8873d8bcece5998e3150fb9fe92c46a8911cf614e9a1c28"

  url "https://github.com/arturborycki/swarm-term/releases/download/v#{version}/Swarm-#{version}.dmg"
  name "Swarm"
  desc "Terminal with persistent sessions, locally and over SSH"
  homepage "https://swarm-term.com/"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on macos: :ventura

  app "Swarm.app"
  binary "#{appdir}/Swarm.app/Contents/MacOS/swarmctl"

  # Sessions live in swarmd: stopping it leaves them running until they end or
  # the Mac restarts.
  uninstall launchctl: "dev.swarm.swarmd",
            quit:      "dev.swarm.Swarm",
            script:    {
              executable:   "#{appdir}/Swarm.app/Contents/MacOS/swarmd",
              args:         ["stop"],
              must_succeed: false,
            }

  zap trash: [
    "~/Library/Application Support/dev.swarm.Swarm",
    "~/Library/Application Support/swarm",
    "~/Library/LaunchAgents/dev.swarm.swarmd.plist",
    "~/Library/Logs/swarm",
    "~/Library/Logs/swarm.log",
    "~/Library/Preferences/dev.swarm.Swarm.plist",
  ]
end
