# Standalone installer & updater for gemini-unbox on Windows (x64 & ARM64)
# Usage (PowerShell):
#   powershell -ExecutionPolicy ByPass -c "irm https://github.com/M-Adoo/gemini-unbox/releases/latest/download/install.ps1 | iex"

$ErrorActionPreference = 'Stop'
$TlsProtocols = [Net.SecurityProtocolType]::Tls12
if ([Enum]::GetNames([Net.SecurityProtocolType]) -contains 'Tls13') {
    $TlsProtocols = $TlsProtocols -bor [Net.SecurityProtocolType]::Tls13
}
[Net.ServicePointManager]::SecurityProtocol = $TlsProtocols

$Repo = if ($env:GEMINI_UNBOX_REPO) { $env:GEMINI_UNBOX_REPO.Trim() } else { 'M-Adoo/gemini-unbox' }
if ($Repo -notmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$') {
    throw "Invalid GEMINI_UNBOX_REPO '$Repo' (expected '<owner>/<repo>')."
}
$Version = if ($env:GEMINI_UNBOX_VERSION) { $env:GEMINI_UNBOX_VERSION.Trim() } else { 'latest' }

$RawArch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
try {
    $RuntimeArch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    if ($RuntimeArch) { $RawArch = $RuntimeArch }
} catch {}

switch -Regex ($RawArch) {
    '^(ARM64|Arm64)$' { $Asset = 'gemini-unbox-aarch64-pc-windows-msvc.exe' }
    '^(AMD64|X64)$'   { $Asset = 'gemini-unbox-x86_64-pc-windows-msvc.exe' }
    default {
        throw "Unsupported Windows architecture '$RawArch' (expected x64 or ARM64)."
    }
}

if ($env:GEMINI_UNBOX_RELEASE_BASE_URL) {
    $BaseUrl = $env:GEMINI_UNBOX_RELEASE_BASE_URL.TrimEnd('/')
    if ($BaseUrl -notmatch '^(https://|file://)') {
        throw "Refusing insecure GEMINI_UNBOX_RELEASE_BASE_URL '$BaseUrl' (only https:// or file:// is permitted)."
    }
} elseif ($Version -eq 'latest') {
    $BaseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $Tag = if ($Version.StartsWith('v') -or $Version.StartsWith('V')) { "v$($Version.Substring(1))" } else { "v$Version" }
    $BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("gemini-unbox-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    $SumsPath = Join-Path $TmpDir 'SHA256SUMS.txt'
    $BinPath  = Join-Path $TmpDir $Asset

    Write-Host "Downloading $Asset and SHA256SUMS.txt from $BaseUrl..."
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/$Asset" -OutFile $BinPath -UseBasicParsing

    $ExpectedSha = $null
    foreach ($Line in Get-Content -Path $SumsPath) {
        $Trimmed = $Line.Trim()
        if ([string]::IsNullOrWhiteSpace($Trimmed) -or $Trimmed.StartsWith('#')) { continue }
        $Parts = $Trimmed -split '\s+', 2
        if ($Parts.Count -lt 2) { continue }
        $FileToken = $Parts[1].TrimStart('*')
        if ($FileToken.StartsWith('./')) { $FileToken = $FileToken.Substring(2) }
        if ($FileToken -eq $Asset) {
            $ExpectedSha = $Parts[0].ToLowerInvariant()
            break
        }
    }

    if (-not $ExpectedSha -or $ExpectedSha -notmatch '^[0-9a-f]{64}$') {
        throw "Could not find a valid SHA-256 digest for '$Asset' in SHA256SUMS.txt — aborting install."
    }

    $ActualSha = (Get-FileHash -Path $BinPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "SHA-256 checksum mismatch for $Asset!`n  expected: $ExpectedSha`n  actual  : $ActualSha"
    }
    Write-Host "Verified SHA-256 checksum: $ActualSha"

    Unblock-File -Path $BinPath -ErrorAction SilentlyContinue

    & $BinPath install
    if ($LASTEXITCODE -ne 0) {
        throw "gemini-unbox install exited with code $LASTEXITCODE"
    }

    if (-not $env:GEMINI_UNBOX_INSTALL_DIR) {
        $TargetDir = Join-Path $HOME '.local\bin'
        $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $PathEntries = if ($UserPath) { $UserPath -split ';' | Where-Object { $_ -ne '' } } else { @() }
        $AlreadyPresent = $false
        foreach ($Entry in $PathEntries) {
            if ($Entry.TrimEnd('\') -ieq $TargetDir.TrimEnd('\')) {
                $AlreadyPresent = $true
                break
            }
        }
        if (-not $AlreadyPresent) {
            $NewUserPath = if ($UserPath) { "$TargetDir;$UserPath" } else { $TargetDir }
            [Environment]::SetEnvironmentVariable('Path', $NewUserPath, 'User')
            $env:Path = "$TargetDir;$env:Path"
            Write-Host "`nAdded '$TargetDir' to your User PATH (run 'gemini-unbox update' anytime to upgrade)."
        }
    }
} finally {
    Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
