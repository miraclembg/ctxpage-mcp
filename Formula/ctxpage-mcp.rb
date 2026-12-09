class CtxpageMcp < Formula
  desc "Local MCP server and CLI in safe Rust for disk-backed paging and search"
  homepage "https://github.com/miraclembg/ctxpage-mcp"
  version "1.1.1"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "9ad633613ddc36a337c2ef34078fdd8fde846d648b20b57b82424ab4e572decd"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "2e4b9a16921452a5e543174c57071e4501375f80ece3dccdc29c1ac76a3096c0"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "f4856ec5837881dd4a82ff6c198e15d452919bb719e44af89629f763e3febafa"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "9dfc0f01917b60d66eacfbf7b38b40ceeba4810a76ea374ba41763a3c2e89170"
    end
  end

  def install
    bin.install "ctxpage-mcp"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ctxpage-mcp --version")
  end
end
