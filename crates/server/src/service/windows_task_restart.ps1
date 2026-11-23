$ErrorActionPreference = 'Stop'
$task = @{ TaskName = $env:CORTANA_TASK_NAME; TaskPath = '\' }
$activeStates = @('Running', 'Queued')
$wasActive = (Get-ScheduledTask @task).State -in $activeStates
if ($wasActive) {
    Stop-ScheduledTask @task
}
$timer = [Diagnostics.Stopwatch]::StartNew()
while ((Get-ScheduledTask @task).State -in $activeStates) {
    if ($timer.Elapsed.TotalSeconds -ge 10) {
        throw 'Cortana task did not stop before the restart deadline'
    }
    Start-Sleep -Milliseconds 100
}
if ($wasActive) {
    # Task Scheduler can report Ready before Windows releases the action's listener.
    Start-Sleep -Seconds 1
}
Start-ScheduledTask @task
