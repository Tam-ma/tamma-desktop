class Tamma < Formula
  desc "Single-machine autonomous development CLI and daemon (tamma + tammad)"
  homepage "https://desktop.tamma.dev"
  version "0.1.0"
  license :cannot_represent

  head "https://github.com/Tam-ma/tamma-desktop.git", branch: "main"

  on_macos do
    on_arm do
      url "https://github.com/Tam-ma/tamma-desktop/releases/download/v#{version}/tamma-cli-macos-arm64.tar.gz"
      sha256 "7404f6f99907dd888cc6fd010514bd73715a1596f06f7f980a083873c086aeac"
    end
    on_intel do
      url "https://github.com/Tam-ma/tamma-desktop/releases/download/v#{version}/tamma-cli-macos-x64.tar.gz"
      sha256 "b9c7e5dab2ed9e2b4f48699306837934d97ca0a62113f5e841e6939d1ad40e1b"
    end
  end

  on_linux do
    on_intel do
      url "https://github.com/Tam-ma/tamma-desktop/releases/download/v#{version}/tamma-cli-linux-x64.tar.gz"
      sha256 "9c99ef5486294229f62d98244f14b966faf02990364017f56d285b3c7bc602a4"
    end
  end

  head do
    depends_on "rust" => :build
  end

  def install
    if build.head?
      system "cargo", "build", "--release", "--locked", "-p", "tamma-cli", "-p", "tammad"
      bin.install "target/release/tamma"
      bin.install "target/release/tammad"
    else
      bin.install "tamma"
      bin.install "tammad"
    end
  end

  test do
    assert_match "tamma", shell_output("#{bin}/tamma --help")
    assert_match "tammad", shell_output("#{bin}/tammad --help")
  end
end
