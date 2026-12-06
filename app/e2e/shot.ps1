# Saves a picture of the whole screen: shot.ps1 <file.png>
param([Parameter(Mandatory)][string]$File)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
$picture = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
$graphics = [System.Drawing.Graphics]::FromImage($picture)
$graphics.CopyFromScreen($screen.Left, $screen.Top, 0, 0, $picture.Size)
$picture.Save($File)
$graphics.Dispose()
$picture.Dispose()
