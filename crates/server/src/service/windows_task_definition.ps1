$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
try {
    $task = $scheduler.GetFolder('\').GetTask($env:CORTANA_TASK_NAME)
} catch {
    $exception = $_.Exception
    while ($exception.InnerException) {
        $exception = $exception.InnerException
    }
    # Only GetTask's ERROR_FILE_NOT_FOUND proves that the requested task is absent.
    if ($exception.HResult -eq -2147024894) {
        '{"installed":false}'
        exit 0
    }
    throw
}
$definition = $task.Definition
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
$principal = $definition.Principal.UserId
$own = ($principal -eq $identity.User.Value) -or ($principal -eq $identity.Name)
if (-not $own -and $principal) {
    try {
        $account = [System.Security.Principal.NTAccount]::new($principal)
        $own = $account.Translate([System.Security.Principal.SecurityIdentifier]) -eq $identity.User
    } catch {
        $own = $false
    }
}
$executable = ''
$arguments = ''
# TASK_ACTION_EXEC is 0. Any other set of actions is not one that Cortana registers.
if (($definition.Actions.Count -eq 1) -and ($definition.Actions.Item(1).Type -eq 0)) {
    $executable = [string]$definition.Actions.Item(1).Path
    $arguments = [string]$definition.Actions.Item(1).Arguments
}
$schedule = ''
$interval = 0
if ($definition.Triggers.Count -eq 1) {
    $trigger = $definition.Triggers.Item(1)
    # TASK_TRIGGER_TIME is 1, TASK_TRIGGER_DAILY is 2, TASK_TRIGGER_LOGON is 9.
    if ($trigger.Type -eq 9) {
        $schedule = 'logon'
    } elseif ($trigger.Type -eq 2) {
        $schedule = 'days'
        $interval = [int]$trigger.DaysInterval
    } elseif (($trigger.Type -eq 1) -and $trigger.Repetition.Interval) {
        $schedule = 'minutes'
        $interval = [int][System.Xml.XmlConvert]::ToTimeSpan($trigger.Repetition.Interval).TotalMinutes
    }
}
[pscustomobject]@{
    installed = $true
    # TASK_STATE_RUNNING is 4.
    running = [int]$task.State -eq 4
    own = [bool]$own
    executable = $executable
    arguments = $arguments
    schedule = $schedule
    interval = $interval
} | ConvertTo-Json -Compress
