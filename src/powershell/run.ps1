# fast-anything's PowerShell launcher: runs the app (FAST_ANYTHING_APP, with the app's own arguments)
# while fast-anything profiles or records it. Not meant to be used by hand.
. (Join-Path $PSScriptRoot 'types.ps1')
[FastAnything.Session]::Start()
$__fa_ok = $true
try {
    # dot-sourced, so the app's functions are still there when the recorder asks them for edge cases
    . $env:FAST_ANYTHING_APP @args
    # `exit N` in a dot-sourced script only ends that script and fails the command, so $? is false then.
    # A native command that failed on the way (git, robocopy...) leaves $LASTEXITCODE behind but not $?,
    # and `pwsh -File app.ps1` exits 0 for it: $LASTEXITCODE only counts after a failed command.
    $__fa_ok = $?
} finally {
    [FastAnything.Session]::Finish()
}
if (-not $__fa_ok) { exit $LASTEXITCODE }
