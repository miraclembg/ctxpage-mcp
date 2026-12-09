class CtxpageMcp < Formula
  desc "Local MCP server and CLI in safe Rust for disk-backed paging and search"
  homepage "https://github.com/miraclembg/ctxpage-mcp"
  version "0.5.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "fd65c82470147748f9d5c4405d48ffc057cc6635bd79b5b4b4a5f7e809e0df87"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-apple-darwin.tar.gz"
      sha256 "4140661e2923f6ab77117b0e8121b9bb534e393374569c997c462abc15f1fa93"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "9cf9183951d6611acc9e127f4d208107974bdc3ea329ffcec1a34bef7a5dbcfb"
    end

    on_intel do
      url "https://github.com/miraclembg/ctxpage-mcp/releases/download/v#{version}/ctxpage-mcp-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "ee204a418be43f0fb6949f75d1d5593acd6ed6076a77d14e4192c1325b3cb837"
    end
  end

  def install
    bin.install "ctxpage-mcp"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/ctxpage-mcp --version")
  end
end
