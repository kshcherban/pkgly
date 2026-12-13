#!/usr/bin/env bash
# ABOUTME: Selects the published base image when the PR only changes non-build inputs.
# ABOUTME: Prints an empty result for changes that require building the checked-out tree.
set -eu

base=$1
image=$2
if git diff --quiet "$base" HEAD -- . \
    ':(exclude)charts' ':(exclude)docs' ':(exclude)tests' \
    ':(exclude).github' ':(exclude)scripts/ci' ':(exclude)README.md'; then
    printf '%s:%s\n' "$image" "$base"
fi
