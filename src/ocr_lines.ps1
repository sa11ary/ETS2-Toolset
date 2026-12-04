param([string]$Image, [string]$Language = "")
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType = WindowsRuntime]
$null = [Windows.Storage.StorageFile, Windows.Foundation, ContentType = WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Foundation, ContentType = WindowsRuntime]

function Await($op, $type) {
  $methods = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -like 'IAsyncOperation*'
  }
  $generic = $methods | Where-Object {
    $_.GetParameters()[0].ParameterType.GetGenericArguments().Count -eq 1
  } | Select-Object -First 1
  $closed = $generic.MakeGenericMethod($type)
  $task = $closed.Invoke($null, @($op))
  $task.GetAwaiter().GetResult()
}

$fileType = [Windows.Storage.StorageFile, Windows.Foundation, ContentType = WindowsRuntime]
$streamType = [Windows.Storage.Streams.IRandomAccessStream, Windows.Foundation, ContentType = WindowsRuntime]
$decoderType = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Foundation, ContentType = WindowsRuntime]
$bitmapType = [Windows.Graphics.Imaging.SoftwareBitmap, Windows.Foundation, ContentType = WindowsRuntime]
$ocrType = [Windows.Media.Ocr.OcrResult, Windows.Foundation, ContentType = WindowsRuntime]

$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($Image)) $fileType
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) $streamType
$decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) $decoderType
$bitmap = Await ($decoder.GetSoftwareBitmapAsync()) $bitmapType

if ($Language) {
  $langType = [Windows.Globalization.Language, Windows.Foundation, ContentType = WindowsRuntime]
  $lang = New-Object $langType($Language)
  $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($lang)
} else {
  $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
}
if ($null -eq $engine) { Write-Output '[]'; exit }

$result = Await ($engine.RecognizeAsync($bitmap)) $ocrType
$lines = @()
foreach ($line in $result.Lines) { $lines += $line.Text }
$lines | ConvertTo-Json -Compress
