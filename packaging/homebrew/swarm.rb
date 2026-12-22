# Homebrew cask for Swarm, for submitting to homebrew/homebrew-cask once the
# repository meets Homebrew's notability rules. scripts/update-homebrew.sh sets
# `version` and `sha256` after each release.
cask "swarm" do
  version "0.2.1"
  sha256 "e125c2e38443d46b56bf43b51bccd31ed9806edc412154a7df7c9368b7532a7b"

  url "https://github.com/arturborycki/swarm-term/releases/download/v#{version}/Swarm-#{version}.dmg"
  name "Swarm"
  desc "Terminal for coding agents, with persistent sessions"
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
