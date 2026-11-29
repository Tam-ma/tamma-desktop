cask "tamma-desktop" do
  arch arm: "arm64", intel: "x64"

  version "0.1.0"
  sha256 arm:   "51a825d5e137a9ee0ed6c2ce878f7af9bec0191278662bb4774e4b9549fcaeff",
         intel: "3639bee34529911227b4572030c0911beae4a5a0889d7fb4310c274dfd0584b4"

  url "https://github.com/Tam-ma/tamma-desktop/releases/download/v#{version}/TammaDesktop-macos-#{arch}.dmg",
      verified: "github.com/Tam-ma/tamma-desktop/"
  name "Tamma Desktop"
  desc "Quiet studio for local-first autonomous engineering"
  homepage "https://desktop.tamma.dev"

  livecheck do
    url :url
    strategy :github_latest
  end

  app "TammaDesktop.app"

  zap trash: [
    "~/Library/Application Support/dev.tamma.desktop",
    "~/Library/Caches/dev.tamma.desktop",
    "~/Library/Preferences/dev.tamma.desktop.plist",
  ]
end
