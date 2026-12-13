$ErrorActionPreference = "Stop"

$Repo = if ($env:GRASS_REPO) { $env:GRASS_REPO } else { "mynameisgrass/grass-launcher" }
$InstallDir = Join-Path $env:LOCALAPPDATA "GrassLauncher"
$ExePath = Join-Path $InstallDir "grass-launcher.exe"

Write-Host "=== Grass Launcher Installer (Windows x64) ===" -ForegroundColor Green
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

$LatestUrl = "https://github.com/$Repo/releases/latest/download/grass-launcher-windows.exe"
$FallbackUrl = "https://cloud1.tailddbdaf.ts.net/proj/grass-launcher/grass-launcher-windows.exe"

Write-Host "Downloading from GitHub Releases ($LatestUrl)..."
try {
    Invoke-WebRequest -Uri $LatestUrl -OutFile "$ExePath.tmp" -UseBasicParsing
} catch {
    Write-Host "GitHub release not found yet; falling back to cloud1 mirror..." -ForegroundColor Yellow
    Invoke-WebRequest -Uri $FallbackUrl -OutFile "$ExePath.tmp" -UseBasicParsing
}

Move-Item -Force "$ExePath.tmp" $ExePath

$WshShell = New-Object -ComObject WScript.Shell
$DesktopLnk = Join-Path ([Environment]::GetFolderPath("Desktop")) "Grass Launcher.lnk"
$Shortcut = $WshShell.CreateShortcut($DesktopLnk)
$Shortcut.TargetPath = $ExePath
$Shortcut.WorkingDirectory = $InstallDir
$Shortcut.Description = "Grass Launcher - Banker SMP"
$Shortcut.Save()

$StartMenuDir = Join-Path ([Environment]::GetFolderPath("StartMenu")) "Programs"
$StartLnk = Join-Path $StartMenuDir "Grass Launcher.lnk"
$Shortcut2 = $WshShell.CreateShortcut($StartLnk)
$Shortcut2.TargetPath = $ExePath
$Shortcut2.WorkingDirectory = $InstallDir
$Shortcut2.Description = "Grass Launcher - Banker SMP"
$Shortcut2.Save()

Write-Host "Installed Grass Launcher to $ExePath and created Desktop + Start Menu shortcuts!" -ForegroundColor Green
Start-Process $ExePath
