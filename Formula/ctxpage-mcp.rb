class CtxpageMcp < Formula
  desc "Local MCP server and CLI in safe Rust for disk-backed paging and search"
  homepage "https://github.com/miraclembg/ctxpage-mcp"
  version "1.1.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "b0ff22f15b40490b9e67ec28a4b4c2d833bca3ef2d51469d92b455e0c379c5f6"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "63fd3a85145a45861dfb451e096ed080ecabb42555e27a9884b5a3211ffffc73"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "21ce67b89500e3a0c83527cce5c83724ed4963189fac6f878d91277b54254181"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "a476cc5d3d9157e639479081ec042d6df96600a367f7ac56b3a64f8eaab01b0f"
    end
  end

  def install
    bin.install "ctxpage-mcp"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ctxpage-mcp --version")
  end
end
