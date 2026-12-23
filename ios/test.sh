#!/bin/sh
# Tests the parts that do not need a phone, on any Mac with the command line tools.
set -e
cd "$(dirname "$0")"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
swiftc -swift-version 5 -o "$out/test" Phoka/Link.swift Phoka/Pacer.swift Phoka/Encoder.swift Tests/main.swift
"$out/test" "$@"
