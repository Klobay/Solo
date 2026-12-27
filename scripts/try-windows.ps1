# Installs Solo, looks whether its windows open, and uninstalls it again.
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'
$folder = "$env:LOCALAPPDATA\Programs\Solo"

function Open-AndClose($file) {
    $program = Start-Process $file -PassThru
    foreach ($i in 1..30) {
        Start-Sleep 1
        $program.Refresh()
        if ($program.HasExited) { throw "$file ended with $($program.ExitCode)" }
        # A few seconds more, for whatever goes wrong after the window opened.
        if ($program.MainWindowHandle -ne 0 -and $i -ge 6) { break }
    }
    if ($program.MainWindowHandle -eq 0) { throw "$file shows no window" }
    Write-Output "$file works, $([int]($program.WorkingSet64 / 1MB)) MB"
    Stop-Process $program
    $program.WaitForExit()
}

function Invoke-Silently($file) {
    $program = Start-Process $file '--silent' -PassThru -Wait
    if ($program.ExitCode -ne 0) { throw "$file --silent ended with $($program.ExitCode)" }
}

Open-AndClose $Setup
Invoke-Silently $Setup
Open-AndClose "$folder\solo.exe"
Open-AndClose "$folder\uninstall.exe"
Invoke-Silently "$folder\uninstall.exe"
if (Test-Path $folder) { throw "The uninstaller left files in $folder" }
