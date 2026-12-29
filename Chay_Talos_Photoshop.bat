@echo off
chcp 65001 >nul
cd /d "%~dp0"
if exist "talos-photoshop.exe" (
    start "" "talos-photoshop.exe"
) else if exist "target\release\talos-photoshop.exe" (
    start "" "target\release\talos-photoshop.exe"
) else (
    echo [Talos Photoshop] Dang bien dich ban Release...
    cargo build --release -p talos-photoshop
    if exist "target\release\talos-photoshop.exe" (
        start "" "target\release\talos-photoshop.exe"
    ) else (
        pause
    )
)
