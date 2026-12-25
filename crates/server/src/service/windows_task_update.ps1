$ErrorActionPreference = 'Stop'
$update = @{
    TaskName = $env:CORTANA_TASK_NAME
    TaskPath = '\'
    Action = New-ScheduledTaskAction -Execute $env:CORTANA_TASK_EXECUTABLE -Argument $env:CORTANA_TASK_ARGUMENTS
}
$interval = [int]$env:CORTANA_TASK_INTERVAL

switch ($env:CORTANA_TASK_SCHEDULE) {
    # The installed trigger and its next run stay.
    'keep' { }
    'minutes' {
        $repetition = New-TimeSpan -Minutes $interval
        $update.Trigger = New-ScheduledTaskTrigger -Once -At ((Get-Date).Add($repetition)) -RepetitionInterval $repetition
    }
    'days' {
        $update.Trigger = New-ScheduledTaskTrigger -Daily -At ((Get-Date).AddDays($interval)) -DaysInterval $interval
    }
    default { throw 'Unknown Cortana task schedule' }
}

# Unlike registering the task again, this keeps its settings and enabled state.
Set-ScheduledTask @update | Out-Null
