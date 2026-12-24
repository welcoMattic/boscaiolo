#!/usr/bin/env bash
# Prints the Homebrew formula for a release, from its SHA256SUMS file.
#   scripts/homebrew-formula.sh 0.1.0 dist/SHA256SUMS > boscaiolo.rb
set -euo pipefail

version=${1:?version, without the leading v}
sums=${2:?path to SHA256SUMS}
base="https://github.com/welcoMattic/boscaiolo/releases/download/v${version}"

sha() {
  local file="boscaiolo-v${version}-$1.tar.gz"
  local hash
  hash=$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$sums")
  [[ -n $hash ]] || { echo "no checksum for $file in $sums" >&2; exit 1; }
  echo "$hash"
}

url() { echo "${base}/boscaiolo-v${version}-$1.tar.gz"; }

# Resolved up front: a failure inside the heredoc's $(…) would not stop the script.
mac_arm=$(sha aarch64-apple-darwin)
mac_intel=$(sha x86_64-apple-darwin)
linux_arm=$(sha aarch64-unknown-linux-musl)
linux_intel=$(sha x86_64-unknown-linux-musl)

cat <<RUBY
class Boscaiolo < Formula
  desc "Overview of every git worktree on this machine"
  homepage "https://github.com/welcoMattic/boscaiolo"
  version "${version}"
  license "MIT"

  on_macos do
    on_arm do
      url "$(url aarch64-apple-darwin)"
      sha256 "${mac_arm}"
    end
    on_intel do
      url "$(url x86_64-apple-darwin)"
      sha256 "${mac_intel}"
    end
  end

  on_linux do
    on_arm do
      url "$(url aarch64-unknown-linux-musl)"
      sha256 "${linux_arm}"
    end
    on_intel do
      url "$(url x86_64-unknown-linux-musl)"
      sha256 "${linux_intel}"
    end
  end

  depends_on "git"

  def install
    bin.install "boscaiolo"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/boscaiolo --version")
    (testpath/"config.toml").write "roots = [\"#{testpath}\"]\n"
    assert_match "no worktree found", shell_output("#{bin}/boscaiolo --config #{testpath}/config.toml list")
  end
end
RUBY
