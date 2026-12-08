param([Parameter(Mandatory=$true)][int]$TargetPid,[Parameter(Mandatory=$true)][long]$HwndValue,[Parameter(Mandatory=$true)][string]$Request)
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName WindowsBase
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class PorticoQAPost {
  [StructLayout(LayoutKind.Sequential)] public struct Point {public int X; public int Y;}
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr handle, out uint pid);
  [DllImport("user32.dll")] public static extern bool ScreenToClient(IntPtr handle, ref Point p);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr handle, uint msg, IntPtr wp, IntPtr lp);
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
}
'@
[void][PorticoQAPost]::SetThreadDpiAwarenessContext([IntPtr](-4))
function Invoke-OwnedRequest([string]$EncodedRequest) {
$handle=[IntPtr]$HwndValue
[uint32]$owner=0
[void][PorticoQAPost]::GetWindowThreadProcessId($handle,[ref]$owner)
if($owner -ne $TargetPid){throw 'Target handle not owned by launched process'}
$root=[Windows.Automation.AutomationElement]::FromHandle($handle)
if($root.Current.ProcessId -ne $TargetPid){throw 'Target mismatch'}
$req=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($EncodedRequest))|ConvertFrom-Json
# Query only the owned window's accessibility subtree; do not capture system-wide nodes.
$all=$root.FindAll([Windows.Automation.TreeScope]::Descendants,[Windows.Automation.Condition]::TrueCondition)
if($req.action -eq 'focus_owned_window') {
 # Explicit activation by the numeric PID, never by title or a global key. The caller checks
 # GetForegroundWindow + PID independently before any pointer/key event is posted.
 $activated=(New-Object -ComObject WScript.Shell).AppActivate([int]$TargetPid)
 try { $root.SetFocus() } catch [System.InvalidOperationException] { }
 [Console]::WriteLine((ConvertTo-Json -Compress -InputObject @{requested=$true;activated=[bool]$activated}));return
}
if($req.action -eq 'list') {
 $out=@(foreach($e in $all){$c=$e.Current;if($c.ProcessId -ne $TargetPid){continue};$r=$c.BoundingRectangle;if($r.IsEmpty){continue};[ordered]@{name=$c.Name;type=$c.ControlType.ProgrammaticName;enabled=$c.IsEnabled;focused=$c.HasKeyboardFocus;x=$r.X;y=$r.Y;w=$r.Width;h=$r.Height}})
 [Console]::WriteLine((ConvertTo-Json -InputObject $out -Depth 4 -Compress));return
}
if($req.action -notin @('click','set_text','text_equals','focus_masked_field','focus_file_editor')){throw 'Unsupported QA operation'}
$hits=@(foreach($e in $all){$c=$e.Current;if($c.ProcessId -eq $TargetPid -and $c.Name -ceq $req.name -and $c.ControlType.ProgrammaticName -eq $req.target.type -and $c.IsEnabled -and -not $c.BoundingRectangle.IsEmpty -and [Math]::Abs($c.BoundingRectangle.X-$req.target.x) -lt 2 -and [Math]::Abs($c.BoundingRectangle.Y-$req.target.y) -lt 2){$e}})
if($hits.Length -ne 1){throw ('Expected exactly one enabled control: '+[string]$req.name+'; count='+$hits.Length)}
if($req.action -eq 'focus_file_editor') {
    if($hits[0].Current.ControlType -ne [Windows.Automation.ControlType]::Edit -or $hits[0].Current.IsPassword -or $req.name -cne 'File text') {throw 'Expected ordinary file editor'}
    $hits[0].SetFocus();[Console]::WriteLine('{"requested":true}');return
}
if($req.action -eq 'focus_masked_field') {
    if($hits[0].Current.ControlType -ne [Windows.Automation.ControlType]::Edit -or -not $hits[0].Current.IsPassword -or $req.name -cne 'Manual password entry') { throw 'Target must be the owned QA masked edit' }
    $hits[0].SetFocus();[Console]::WriteLine('{"requested":true}');return
}
if($req.action -in @('set_text','text_equals')) {
    if($hits[0].Current.ControlType -ne [Windows.Automation.ControlType]::Edit -or $hits[0].Current.IsPassword){throw 'Only ordinary text fields in the test window may be set'}
    $provider=$null
    if($hits[0].TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern,[ref]$provider) -and -not ([Windows.Automation.ValuePattern]$provider).Current.IsReadOnly){
        if($req.action -eq 'text_equals') {
            # Compare only the expected synthetic value; never return field contents.
            $matchesExpected=([Windows.Automation.ValuePattern]$provider).Current.Value -ceq [string]$req.target.qa_value
            [Console]::WriteLine((ConvertTo-Json -Compress -InputObject @{matches=[bool]$matchesExpected}));return
        }
        ([Windows.Automation.ValuePattern]$provider).SetValue([string]$req.target.qa_value)
        [Console]::WriteLine('{"edited":true}');return
    }
    throw 'The target exposes no writable ValuePattern'
}
$invoke=$null
if($hits[0].TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern,[ref]$invoke)) {
    ([Windows.Automation.InvokePattern]$invoke).Invoke()
    [Console]::WriteLine('{"invoked":true}');return
}
$selection=$null
if($hits[0].TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern,[ref]$selection)) {
    ([Windows.Automation.SelectionItemPattern]$selection).Select()
    [Console]::WriteLine('{"selected":true}');return
}
$toggle=$null
if($hits[0].TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern,[ref]$toggle)) {
    ([Windows.Automation.TogglePattern]$toggle).Toggle()
    [Console]::WriteLine('{"toggled":true}');return
}
$r=$hits[0].Current.BoundingRectangle
$p=[PorticoQAPost+Point]::new();$p.X=[int]($r.X+$r.Width/2);$p.Y=[int]($r.Y+$r.Height/2)
if(-not [PorticoQAPost]::ScreenToClient($handle,[ref]$p)){throw 'Invalid target coordinates'}
if($p.X -lt 0 -or $p.Y -lt 0 -or $p.X -gt 32767 -or $p.Y -gt 32767){throw 'Position outside target'}
$pos=[IntPtr](($p.Y -shl 16) -bor $p.X)
if(-not [PorticoQAPost]::PostMessageW($handle,0x0200,[IntPtr]0,$pos)){throw 'Move failed'}
Start-Sleep -Milliseconds 70
if(-not [PorticoQAPost]::PostMessageW($handle,0x0201,[IntPtr]1,$pos)){throw 'Down failed'}
Start-Sleep -Milliseconds 65
if(-not [PorticoQAPost]::PostMessageW($handle,0x0202,[IntPtr]0,$pos)){throw 'Up failed'}
[Console]::WriteLine('{"posted":true}')
}
# One helper belongs to one target, never to the desktop. Every request revalidates the PID,
# HWND and current UIA nodes; only assembly loading is reused. No global input or UI cache.
if($Request -ne 'PORTICO_QA_STREAM') { Invoke-OwnedRequest $Request; exit 0 }
while($null -ne ($line=[Console]::ReadLine())) {
 try { if($line.Length -gt 65536) { throw 'QA message too long' }; Invoke-OwnedRequest $line }
 catch { [Console]::WriteLine((ConvertTo-Json -Compress -InputObject @{qa_error=$_.Exception.Message})); [Console]::Out.Flush();exit 2 }
 [Console]::Out.Flush()
}
