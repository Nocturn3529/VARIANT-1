$ErrorActionPreference = "Stop"
$projectRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$workerPython = Join-Path $projectRoot "worker\.venv\Scripts\python.exe"
if (-not (Test-Path -LiteralPath $workerPython)) {
    throw "Worker venv not found. Run npm run setup:dev first."
}
& $workerPython (Join-Path $PSScriptRoot "generate_worker_lock.py") @args
if ($LASTEXITCODE -ne 0) { throw "Dependency validation failed; existing lock was preserved." }
