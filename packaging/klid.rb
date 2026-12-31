# typed: strict
# frozen_string_literal: true

# Homebrew formula. Copy it to Formula/klid.rb in the repository "homebrew-tap".
# After tagging a new release, update url and sha256: curl -L <url> | shasum -a 256
class Klid < Formula
  desc "Keyboard-first password manager"
  homepage "https://github.com/amir-habibvand/klid"
  url "https://github.com/amir-habibvand/klid/archive/refs/tags/v0.3.1.tar.gz"
  sha256 "2fada4338c89f642f5bfb7b2f502d533c1744aa3e60487dda0a3e9f39d9c6fdf"
  license "GPL-3.0-only"
  head "https://github.com/amir-habibvand/klid.git", branch: "main"

  depends_on "rust" => :build
  depends_on macos: :sonoma

  def install
    system "scripts/bundle.sh", prefix
    bin.install_symlink prefix/"Klid.app/Contents/MacOS/Klid" => "klid"
  end

  def caveats
    <<~EOS
      Create your vault, then start Klid:
        klid init
        klid start
      Then press Control-Shift-K to find a password.

      To teach Claude Code, Codex and other AI agents to use it:
        klid skill install
    EOS
  end

  test do
    ENV["KLID_DIR"] = testpath/"data"
    pipe_output("#{bin}/klid init", "correct horse battery\n", 0)
    pipe_output("#{bin}/klid add hello -g", "correct horse battery\n", 0)
    assert_match "hello", pipe_output("#{bin}/klid ls", "correct horse battery\n", 0)
  end
end
