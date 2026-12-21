param(
    [string]$TargetDir,
    [string]$DistDir,
    [switch]$Installer
)

$ErrorActionPreference = "Stop"

$RootDir = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if ([string]::IsNullOrWhiteSpace($TargetDir)) {
    $TargetDir = Join-Path $RootDir "target"
}
if ([string]::IsNullOrWhiteSpace($DistDir)) {
    $DistDir = Join-Path $RootDir "dist"
}

$WorkspaceManifest = Get-Content (Join-Path $RootDir "Cargo.toml") -Raw
$VersionMatch = [regex]::Match($WorkspaceManifest, '(?m)^version = "([^"]+)"')
if (-not $VersionMatch.Success) {
    throw "Could not determine the workspace version"
}
$Version = $VersionMatch.Groups[1].Value

$Architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($Architecture -ne [System.Runtime.InteropServices.Architecture]::X64) {
    throw "Unsupported Windows packaging architecture: $Architecture"
}

& cargo build --locked --manifest-path (Join-Path $RootDir "Cargo.toml") --package panes-app --release --target-dir $TargetDir
if ($LASTEXITCODE -ne 0) {
    throw "Cargo release build failed with exit code $LASTEXITCODE"
}

$Binary = Join-Path (Join-Path $TargetDir "release") "panes.exe"
if (-not (Test-Path $Binary -PathType Leaf)) {
    throw "Expected release binary at $Binary"
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
$DistDir = (Resolve-Path -LiteralPath $DistDir).Path
$StagingDir = Join-Path $DistDir ([guid]::NewGuid().ToString())
$Archive = Join-Path $DistDir "panes-v$Version-windows-x86_64.zip"
New-Item -ItemType Directory -Path $StagingDir | Out-Null

try {
    Copy-Item $Binary (Join-Path $StagingDir "panes.exe")
    Copy-Item (Join-Path $RootDir "README.md") (Join-Path $StagingDir "README.md")
    Compress-Archive -Path (Join-Path $StagingDir "*") -DestinationPath $Archive -Force
    Write-Output "Created $Archive"
    if (-not $Installer) { return }

    $Compiler = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
    if (-not $Compiler) {
        $Compiler = Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"
    }
    if (-not (Test-Path -LiteralPath $Compiler)) {
        throw "Install Inno Setup 6.7 or later to build the Windows installer."
    }

    # Bundle the signed bootstrapper for machines missing the Settings runtime.
    $Bootstrapper = Join-Path $StagingDir "MicrosoftEdgeWebview2Setup.exe"
    Invoke-WebRequest -Uri "https://go.microsoft.com/fwlink/p/?LinkId=2124703" -OutFile $Bootstrapper
    $Signature = Get-AuthenticodeSignature -LiteralPath $Bootstrapper
    if ($Signature.Status -ne "Valid" -or $Signature.SignerCertificate.Subject -notmatch '(^|, )O=Microsoft Corporation(,|$)') {
        throw "Unable to verify the Microsoft WebView2 bootstrapper signature."
    }

    Add-Type -AssemblyName System.Drawing
    $Icon = [System.Drawing.Icon]::new((Join-Path $RootDir "assets/windows/Panes.ico"), 256, 256)
    $Bitmap = $Icon.ToBitmap()
    try {
        $Bitmap.Save((Join-Path $StagingDir "Panes.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $Bitmap.Dispose()
        $Icon.Dispose()
    }

    & $Compiler "/Qp" "/O$DistDir" "/DStage=$StagingDir" "/DAppVersion=$Version" (Join-Path $RootDir "assets/windows/Panes.iss")
    if ($LASTEXITCODE -ne 0) {
        throw "Inno Setup failed with exit code $LASTEXITCODE"
    }
} finally {
    Remove-Item -LiteralPath $StagingDir -Recurse -Force
}
