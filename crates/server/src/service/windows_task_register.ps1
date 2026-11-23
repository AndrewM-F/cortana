$ErrorActionPreference = 'Stop'
$account = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel Limited
$action = New-ScheduledTaskAction -Execute $env:CORTANA_TASK_EXECUTABLE -Argument $env:CORTANA_TASK_ARGUMENTS
$interval = [int]$env:CORTANA_TASK_INTERVAL

switch ($env:CORTANA_TASK_SCHEDULE) {
    'logon' {
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User $account
        $trigger.Delay = 'PT30S'
    }
    'minutes' {
        $repetition = New-TimeSpan -Minutes $interval
        $trigger = New-ScheduledTaskTrigger -Once -At ((Get-Date).Add($repetition)) -RepetitionInterval $repetition
    }
    'days' {
        $trigger = New-ScheduledTaskTrigger -Daily -At ((Get-Date).AddDays($interval)) -DaysInterval $interval
    }
    default { throw 'Unknown Cortana task schedule' }
}

Register-ScheduledTask -TaskName $env:CORTANA_TASK_NAME -Action $action -Principal $principal -Trigger $trigger | Out-Null
