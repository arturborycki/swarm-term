#!/usr/bin/env bash
# Runs the tests of the app's Swift parts that need no screen, on this Mac.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
xcrun swiftc -swift-version 5 -o "$out/tests" Swarm/Workspace.swift Swarm/HostStore.swift Swarm/Hints.swift Shared/Board.swift tests/main.swift
"$out/tests"
