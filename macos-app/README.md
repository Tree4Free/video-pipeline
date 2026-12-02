# macos-app

Native macOS-Menüleisten-App (SwiftUI), die Encoder und Hash-Worker als Kindprozesse startet. Konzept: Design-Doc 11.2.

| Pfad | Inhalt |
|---|---|
| `Sources/VideoPipelineCore` | Logik ohne UI (Foundation), baut auch unter Linux |
| `Sources/VideoPipeline` | SwiftUI-App (nur macOS) |
| `Tests/VideoPipelineCoreTests` | XCTest |
| `Resources/Info.plist` | Vorlage (`@VERSION@`, `@BUILD@`), `LSUIElement = true` |
| `scripts/build-app.sh` | baut, bündelt, signiert ad hoc, zippt (`build/`) |

```bash
# macOS (Xcode 15+, brew install swift-format)
swift-format lint --strict --recursive Package.swift Sources Tests
swift test
scripts/build-app.sh

# Nur Core + Tests unter Linux
docker run --rm -v "$PWD/..:/src" -w /src/macos-app swift:5.10 swift test
```
