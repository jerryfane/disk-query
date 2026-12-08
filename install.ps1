$ErrorActionPreference = 'Stop'

$Repo = 'revofusion/disk-query'
$Version = if ($env:DQ_VERSION) { $env:DQ_VERSION } else { 'latest' }
$InstallDir = if ($env:DQ_INSTALL_DIR) { $env:DQ_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'dq\bin' }

$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
switch ($arch) {
    'X64'   { $target = 'x86_64-pc-windows-msvc' }
    'Arm64' { $target = 'aarch64-pc-windows-msvc' }
    default { throw "Unsupported Windows architecture: $arch (build from source with: cargo install --git https://github.com/$Repo)" }
}

$archive = "dq-$target.zip"
if ($Version -eq 'latest') {
    $baseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $baseUrl = "https://github.com/$Repo/releases/download/$Version"
}

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("dq-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $zipPath = Join-Path $tmpDir $archive
    Write-Host "Downloading $archive ($Version)..."
    Invoke-WebRequest -Uri "$baseUrl/$archive" -OutFile $zipPath -UseBasicParsing

    $checksumsPath = Join-Path $tmpDir 'checksums.txt'
    try {
        Invoke-WebRequest -Uri "$baseUrl/checksums.txt" -OutFile $checksumsPath -UseBasicParsing
        $match = Select-String -Path $checksumsPath -Pattern ([regex]::Escape($archive)) | Select-Object -First 1
        if ($match) {
            $expected = ($match.Line -split '\s+')[0].Trim().ToLowerInvariant()
            $actual = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                throw "Checksum mismatch for $archive (expected $expected, got $actual)"
            }
            Write-Host "Verified SHA256 checksum."
        }
    } catch {
        if ($_.Exception.Message -like 'Checksum mismatch*') { throw }
    }

    Expand-Archive -Path $zipPath -DestinationPath $tmpDir -Force
    $srcExe = Join-Path $tmpDir 'dq.exe'
    if (-not (Test-Path $srcExe)) {
        throw "Extracted archive did not contain dq.exe"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $destExe = Join-Path $InstallDir 'dq.exe'
    Copy-Item -Path $srcExe -Destination $destExe -Force

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = if ($userPath) { $userPath -split ';' } else { @() }
    if ($parts -notcontains $InstallDir) {
        $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        $env:Path = "$env:Path;$InstallDir"
        Write-Host "Added $InstallDir to your user PATH."
    }

    $ver = & $destExe --version
    Write-Host "Installed $ver to $destExe"
    Write-Host ""
    Write-Host "Quick start (run in an elevated terminal for WizTree-class NTFS MFT scan): dq scan C:\"
} finally {
    Remove-Item -Path $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
