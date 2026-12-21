param([Parameter(Mandatory)][string]$Installer)

$ErrorActionPreference = "Stop"
$Installer = (Resolve-Path -LiteralPath $Installer).Path
$RunKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$ConfigDir = Join-Path $env:APPDATA "panes"
$Config = Join-Path $ConfigDir "config.toml"
$Shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Panes.lnk"
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\io.github.martinbha.panes_is1"
if ($env:GITHUB_ACTIONS -ne "true" -or (Test-Path $ConfigDir) -or (Test-Path $UninstallKey) -or
    (Test-Path $Shortcut) -or (Get-ItemProperty -Path $RunKey -Name Panes -ErrorAction SilentlyContinue)) {
    throw "Run this installation test only on a clean CI runner."
}

function Invoke-InstallerTestStep([string]$File, [string]$Arguments) {
    $Process = Start-Process -FilePath $File -ArgumentList $Arguments -Wait -PassThru
    if ($Process.ExitCode -ne 0) {
        throw "$File failed with exit code $($Process.ExitCode)"
    }
}

$Silent = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART"
$InstallDir = Join-Path $env:RUNNER_TEMP "Panes Test"
$Binary = Join-Path $InstallDir "panes.exe"
$InstallArgs = "$Silent /DIR=`"$InstallDir`""
Invoke-InstallerTestStep $Installer $InstallArgs
if (-not (Test-Path $Shortcut) -or -not (Test-Path $UninstallKey)) {
    throw "Missing Start Menu shortcut or per-user uninstall registration"
}
Invoke-InstallerTestStep $Binary "--runtime-summary"

New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null
Set-Content -LiteralPath $Config -Value "[layout]`ngap = 8"
$Before = (Get-FileHash $Config).Hash
New-Item -Path $RunKey -ErrorAction SilentlyContinue | Out-Null
Set-ItemProperty -Path $RunKey -Name Panes -Value ('"' + $Binary + '"')
Invoke-InstallerTestStep $Installer $InstallArgs
if ((Get-FileHash $Config).Hash -ne $Before -or
    (Get-ItemPropertyValue $RunKey Panes) -ne ('"' + $Binary + '"')) {
    throw "Reinstall changed settings or the launch-at-login registration"
}

Invoke-InstallerTestStep (Join-Path $InstallDir "unins000.exe") $Silent
if ((Test-Path $Binary) -or (Test-Path $Shortcut) -or (Test-Path $UninstallKey) -or
    (Get-ItemProperty -Path $RunKey -Name Panes -ErrorAction SilentlyContinue) -or
    (Get-FileHash $Config).Hash -ne $Before) {
    throw "Uninstall left an installed file or registration, or removed user settings"
}
