param(
    [switch]$Uninstall,
    [switch]$FromSource,
    [string]$InstallDir = $(if ($env:SPIDGET_INSTALL_DIR) { $env:SPIDGET_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "spidget" })
)

$ErrorActionPreference = "Stop"

$Repo = "robinpnalex/spidget"
$BinName = "spidget.exe"
$ExePath = Join-Path $InstallDir $BinName
$ShortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Spidget.lnk"

function Remove-FromUserPath([string]$Dir) {
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not $current) { return }
    $parts = $current -split ";" | Where-Object { $_ -and ($_.TrimEnd("\") -ine $Dir.TrimEnd("\")) }
    [Environment]::SetEnvironmentVariable("Path", ($parts -join ";"), "User")
}

function Add-ToUserPath([string]$Dir) {
    $current = [Environment]::GetEnvironmentVariable("Path", "User")
    $parts = if ($current) { $current -split ";" | Where-Object { $_ } } else { @() }
    $exists = $parts | Where-Object { $_.TrimEnd("\") -ieq $Dir.TrimEnd("\") }
    if (-not $exists) {
        $newPath = ($parts + $Dir) -join ";"
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    }
    if (($env:Path -split ";") -notcontains $Dir) {
        $env:Path = "$Dir;$env:Path"
    }
}

if ($Uninstall) {
    Write-Host "Removing spidget..."
    Stop-Process -Name "spidget" -Force -ErrorAction SilentlyContinue
    if (Test-Path $ExePath) { Remove-Item -Force $ExePath }
    if (Test-Path $ShortcutPath) { Remove-Item -Force $ShortcutPath }
    if ((Test-Path $InstallDir) -and -not (Get-ChildItem -Force $InstallDir)) {
        Remove-Item -Force $InstallDir
    }
    Remove-FromUserPath $InstallDir
    Write-Host "Uninstalled spidget."
    exit 0
}

$arch = $env:PROCESSOR_ARCHITECTURE
switch ($arch) {
    "AMD64" { $Target = "windows-x86_64" }
    default {
        throw "Unsupported Windows architecture: $arch (use -FromSource with Rust installed)"
    }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

function Install-FromSource {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "No prebuilt binary available for $Target and cargo is not installed. Install Rust from https://rustup.rs and re-run."
    }
    Write-Host "Building spidget from source via cargo..."
    $tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("spidget-src-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tmpRoot | Out-Null
    try {
        & cargo install --git "https://github.com/$Repo.git" --root $tmpRoot --force
        if ($LASTEXITCODE -ne 0) { throw "cargo install failed with exit code $LASTEXITCODE" }
        Stop-Process -Name "spidget" -Force -ErrorAction SilentlyContinue
        Copy-Item -Force (Join-Path $tmpRoot "bin\$BinName") $ExePath
    } finally {
        Remove-Item -Recurse -Force $tmpRoot -ErrorAction SilentlyContinue
    }
}

function Install-Prebuilt {
    $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("spidget-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    try {
        $zipName = "spidget-$Target.zip"
        $baseUrl = "https://github.com/$Repo/releases/latest/download"
        $zipPath = Join-Path $tmpDir $zipName
        $shaPath = Join-Path $tmpDir "$zipName.sha256"

        Write-Host "Downloading $zipName..."
        try {
            Invoke-WebRequest -Uri "$baseUrl/$zipName" -OutFile $zipPath -UseBasicParsing
        } catch {
            return $false
        }

        try {
            Invoke-WebRequest -Uri "$baseUrl/$zipName.sha256" -OutFile $shaPath -UseBasicParsing
            $expected = ((Get-Content -Raw $shaPath).Trim() -split "\s+")[0].ToLowerInvariant()
            $actual = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($expected -ne $actual) {
                throw "SHA-256 checksum mismatch for $zipName (expected $expected, got $actual)"
            }
            Write-Host "Verified SHA-256 checksum."
        } catch {
            if ($_.Exception.Message -like "SHA-256 checksum mismatch*") { throw }
        }

        Expand-Archive -Path $zipPath -DestinationPath $tmpDir -Force
        Stop-Process -Name "spidget" -Force -ErrorAction SilentlyContinue
        Copy-Item -Force (Join-Path $tmpDir $BinName) $ExePath
        return $true
    } finally {
        Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
    }
}

if ($FromSource) {
    Install-FromSource
} else {
    if (-not (Install-Prebuilt)) {
        Write-Host "Prebuilt binary unavailable for $Target; falling back to source build..."
        Install-FromSource
    }
}

Add-ToUserPath $InstallDir

try {
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut($ShortcutPath)
    $shortcut.TargetPath = $ExePath
    $shortcut.WorkingDirectory = $InstallDir
    $shortcut.Description = "Lightweight floating album-art & synced lyrics widget"
    $shortcut.Save()
} catch {
    # Non-fatal if Start Menu shortcut creation fails
}

Write-Host "Installed spidget to $ExePath"
Write-Host "Run 'spidget' (open a new terminal if PATH was just updated) or launch 'Spidget' from Start Menu."
