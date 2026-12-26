# Says how many special rights a program has here. With none at all, whoami only
# fails and says nothing that a test could rely on.
Add-Type -Namespace U -Name T -MemberDefinition '
  [DllImport("kernel32.dll")] public static extern System.IntPtr GetCurrentProcess();
  [DllImport("advapi32.dll")] public static extern bool OpenProcessToken(System.IntPtr process, uint access, out System.IntPtr token);
  [DllImport("advapi32.dll")] public static extern bool GetTokenInformation(System.IntPtr token, int kind, byte[] buffer, int size, out int needed);'
$token = [IntPtr]::Zero
$needed = 0
$buffer = New-Object byte[] 4096
$good = [U.T]::OpenProcessToken([U.T]::GetCurrentProcess(), 8, [ref]$token) -and [U.T]::GetTokenInformation($token, 3, $buffer, 4096, [ref]$needed)
"rights: $good $([BitConverter]::ToUInt32($buffer, 0))"
