cask "camdeck" do
  version "0.4.3"
  sha256 "ae7da62f6db756b2e74eefc004fc41d4eb9c303a4fb8a891e52d8e894ddaced8"

  url "https://github.com/thevrus/camdeck/releases/download/v#{version}/Camdeck.dmg"
  name "Camdeck"
  desc "Webcam controls: zoom, exposure, colour and presets"
  homepage "https://github.com/thevrus/camdeck"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on macos: :tahoe

  app "Camdeck.app"

  zap trash: [
    "~/Library/Application Support/Camdeck",
    "~/Library/Caches/app.camdeck",
    "~/Library/Preferences/app.camdeck.plist",
  ]
end
