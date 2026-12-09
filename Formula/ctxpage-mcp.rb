class CtxpageMcp < Formula
  desc "Local MCP server and CLI in safe Rust for disk-backed paging and search"
  homepage "https://github.com/miraclembg/ctxpage-mcp"
  version "0.3.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "15264ba04db3fd87bb25efe5d2b1746dd085d332cb880155e58ca5d78792ecc6"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "8786db1631d7c06ca749243250fadc63199ef9ba70862501b481f7f6188509a0"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "75e504b2ef9e2bf6d9c853ae8c93997af59cc93e26731addb24d1acb62f74eed"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "e4b6a04de4d8cadc4ec4abb7fadbb97dfaf3727f0b55ef71bf212b25d2cfaa6e"
    end
  end

  def install
    bin.install "ctxpage-mcp"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ctxpage-mcp --version")
  end
end
