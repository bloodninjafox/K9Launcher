$ErrorActionPreference = 'Stop'
$goose = (Get-Command goose.exe -CommandType Application -ErrorAction Stop).Source
$previousGooseHome = $env:GOOSE_HOME
$env:GOOSE_HOME = Join-Path $PSScriptRoot '.goose'
Push-Location $PSScriptRoot
try {
    & $goose build --offline --shared --include slab-shim.h --header slab-abi.h -o shared-scratch.dll slab.goose
    if ($LASTEXITCODE -ne 0) { throw "Goose build failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
    $env:GOOSE_HOME = $previousGooseHome
}
