@echo off
chcp 65001 >nul
cd /d "%~dp0"
if exist "target\release\photocraft.exe" (
    start "" "target\release\photocraft.exe"
) else (
    echo [PhotoCraft] Dang bien dich ban Release...
    cargo build --release -p photocraft
    if exist "target\release\photocraft.exe" (
        start "" "target\release\photocraft.exe"
    ) else (
        pause
    )
)
