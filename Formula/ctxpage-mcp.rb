class CtxpageMcp < Formula
  desc "Local MCP server and CLI in safe Rust for disk-backed paging and search"
  homepage "https://github.com/miraclembg/ctxpage-mcp"
  version "0.4.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "f074942abdb21f96d01401be1bf6e8a8877f35375f54b98a325fcfcdf606a9d1"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "60919d88c5187b966cbb64fc1ca3d405974cd1ebf23e778b6e2df5a3eab224d0"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "4920cded6943f1d64ec6579f81199c6600251557f904f497af7723b6739f4682"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "c0684c64eb7c0aa1ed03f1266750da4f00ce2c997985127ce1e5b11c99b5a499"
    end
  end

  def install
    bin.install "ctxpage-mcp"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ctxpage-mcp --version")
  end
end
