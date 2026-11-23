$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
try {
    $task = $folder.GetTask('__CORTANA_TASK__')
} catch {
    $exception = $_.Exception
    while ($exception.InnerException) {
        $exception = $exception.InnerException
    }
    # Only GetTask's ERROR_FILE_NOT_FOUND proves that the requested task is absent.
    if ($exception.HResult -eq -2147024894) {
        '{"installed":false,"state":null,"last_exit_status":null}'
        exit 0
    }
    throw
}
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
$principal = $task.Definition.Principal.UserId
if (($principal -ne $identity.User.Value) -and ($principal -ne $identity.Name)) {
    $account = [System.Security.Principal.NTAccount]::new($principal)
    $principalSid = $account.Translate([System.Security.Principal.SecurityIdentifier])
    if ($principalSid -ne $identity.User) {
        throw 'Task principal does not match the current user'
    }
}
[pscustomobject]@{
    installed = $true
    state = [int]$task.State
    last_exit_status = [int]$task.LastTaskResult
} | ConvertTo-Json -Compress
