# Records Stipple's headset prompts with a neural text-to-speech model
# (Kokoro, run by sherpa-onnx) into assets\voice\*.wav, which the build puts
# into stipple.exe. Run it again after changing a line below; nothing here is
# needed at run time.
#
#   1. sherpa-onnx for Windows (x64, shared, Release) from
#      https://github.com/k2-fsa/sherpa-onnx/releases
#   2. a Kokoro model from the "tts-models" release of the same repository,
#      e.g. kokoro-multi-lang-v1_0
#   3. powershell -ExecutionPolicy Bypass -File tools\voice\make-voice.ps1 `
#        -Tts <sherpa>\bin\sherpa-onnx-offline-tts.exe -Model <kokoro folder>
param(
    [Parameter(Mandatory)] [string]$Tts,
    [Parameter(Mandatory)] [string]$Model,
    # Kokoro v1.0 speaker: 3 = af_heart (US English, female)
    [int]$Sid = 3,
    [double]$Speed = 0.85,
    # the pause at each | of a line ("Battery, | fifty percent."), word to word
    [int]$PauseMs = 100,
    [string]$Out = "",
    # "us" or "gb": which pronunciation dictionary (British voices sound right with gb)
    [string]$Accent = "us",
    # record just this one line, as <Name>.wav (for trying voices); | marks a pause
    [string]$Text = "",
    [string]$Name = "sample"
)
$ErrorActionPreference = 'Stop'
if (-not $Out) { $Out = Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) "assets/voice" }

# Each line is spoken in one go; the pause Kokoro makes at a | is then set to
# exactly $PauseMs. Of , ; : . and ..., only "..." gave a pause after
# "Battery" in every line (a comma doesn't before forty, fifty, sixty, ninety
# or full).
$words = @{ 10 = 'ten'; 20 = 'twenty'; 30 = 'thirty'; 40 = 'forty'; 50 = 'fifty'; 60 = 'sixty'; 70 = 'seventy'; 80 = 'eighty'; 90 = 'ninety' }
$lines = [ordered]@{}
foreach ($p in 10, 20, 30, 40, 50, 60, 70, 80, 90) { $lines["battery_$p"] = "Battery... | $($words[$p]) percent." }
$lines['battery_full'] = 'Battery... | full.'
$lines['battery_low'] = 'Battery... | low, please charge.'
if ($Text) { $lines = [ordered]@{ $Name = $Text } }

# Trim, set the pauses, level and fade one clip, then save it as 16-bit mono PCM.
Add-Type @"
using System; using System.IO; using System.Collections.Generic;
public static class Clip {
  const float Quiet = 0.01f;
  // Silent stretches (10 ms windows under 0.004 RMS, 30 ms or longer) from
  // 300 ms into the speech on, so not inside the first word; [start, end) pairs.
  static List<int[]> Gaps(float[] x, int first, int last, int rate) {
    var gaps = new List<int[]>(); int w = rate / 100, start = -1;
    for (int i = first + rate * 3 / 10; i + w <= last; i += w) {
      double e = 0; for (int j = i; j < i + w; j++) e += x[j] * x[j];
      bool q = Math.Sqrt(e / w) < 0.004;
      if (q && start < 0) start = i;
      if (!q && start >= 0) { if (i - start >= 3 * w) gaps.Add(new[] { start, i }); start = -1; }
    }
    return gaps;
  }
  static float[] Read(string src, ref int rate) {
    var b = File.ReadAllBytes(src);
    int ch = 1, bits = 16, fmtTag = 1, pos = 12;
    while (pos + 8 <= b.Length) {
      string id = System.Text.Encoding.ASCII.GetString(b, pos, 4); int n = BitConverter.ToInt32(b, pos + 4);
      if (id == "fmt ") { fmtTag = BitConverter.ToUInt16(b, pos + 8); ch = BitConverter.ToUInt16(b, pos + 10); rate = BitConverter.ToInt32(b, pos + 12); bits = BitConverter.ToUInt16(b, pos + 22); }
      if (id == "data") {
        n = Math.Min(n, b.Length - pos - 8); int step = bits / 8 * ch; var x = new float[n / step];
        for (int i = 0; i < x.Length; i++) {
          int o = pos + 8 + i * step;
          x[i] = (bits == 32 && fmtTag == 3) ? BitConverter.ToSingle(b, o) : BitConverter.ToInt16(b, o) / 32768f;
        }
        return x;
      }
      pos += 8 + n + (n & 1);
    }
    throw new Exception("no audio in " + src);
  }
  // Sets the first `pauses` silent stretches to pauseMs each; returns their old lengths.
  public static string Tidy(string src, int pauses, int pauseMs, string dst) {
    int rate = 24000; float[] x = Read(src, ref rate);
    int first = 0, last = x.Length - 1;
    while (first < last && Math.Abs(x[first]) < Quiet) first++;
    while (last > first && Math.Abs(x[last]) < Quiet) last--;
    var gaps = Gaps(x, first, last, rate);
    if (gaps.Count < pauses) throw new Exception("no pause found in " + src);
    first = Math.Max(0, first - rate * 30 / 1000); last = Math.Min(x.Length - 1, last + rate * 40 / 1000);
    var y = new List<float>(); string said = ""; int pos = first, edge = rate * 10 / 1000;
    for (int g = 0; g < pauses; g++) {
      int s = gaps[g][0], e = gaps[g][1];
      said += (said == "" ? "" : ", ") + ((e - s) * 1000 / rate) + " ms";
      // keep 10 ms of each quiet edge, silence in between
      for (int i = pos; i < s + edge; i++) y.Add(x[i]);
      for (int i = 0; i < rate * Math.Max(0, pauseMs - 20) / 1000; i++) y.Add(0f);
      pos = e - edge;
    }
    for (int i = pos; i <= last; i++) y.Add(x[i]);
    int fade = rate * 5 / 1000;
    for (int i = 0; i < fade && i < y.Count; i++) { y[i] *= i / (float)fade; y[y.Count - 1 - i] *= i / (float)fade; }
    float peak = 0; foreach (float v in y) peak = Math.Max(peak, Math.Abs(v));
    float gain = peak > 0 ? 0.6f / peak : 1f;                  // peaks at -4.4 dBFS
    int lead = rate * 120 / 1000, tail = rate * 60 / 1000;     // the headset wakes up on the first samples
    var pcm = new short[lead + y.Count + tail];
    for (int i = 0; i < y.Count; i++) pcm[lead + i] = (short)Math.Max(-32767, Math.Min(32767, y[i] * gain * 32767));
    using (var w = new BinaryWriter(File.Create(dst))) {
      w.Write("RIFF".ToCharArray()); w.Write(36 + pcm.Length * 2); w.Write("WAVE".ToCharArray());
      w.Write("fmt ".ToCharArray()); w.Write(16); w.Write((short)1); w.Write((short)1); w.Write(rate); w.Write(rate * 2); w.Write((short)2); w.Write((short)16);
      w.Write("data".ToCharArray()); w.Write(pcm.Length * 2); foreach (var s in pcm) w.Write(s);
    }
    return said;
  }
}
"@

$m = (Resolve-Path $Model).Path
$args0 = @("--kokoro-model=$m\model.onnx", "--kokoro-voices=$m\voices.bin", "--kokoro-tokens=$m\tokens.txt", "--kokoro-data-dir=$m\espeak-ng-data")
if (Test-Path "$m\lexicon-$Accent-en.txt") { $args0 += "--kokoro-lexicon=$m\lexicon-$Accent-en.txt" }
if (Test-Path "$m\dict") { $args0 += "--kokoro-dict-dir=$m\dict" }
$args0 += @("--sid=$Sid", "--kokoro-length-scale=$([math]::Round(1.0 / $Speed, 3))", '--num-threads=4')

New-Item -ItemType Directory -Force $Out | Out-Null
$tmp = Join-Path ([IO.Path]::GetTempPath()) "stipple-voice"
New-Item -ItemType Directory -Force $tmp | Out-Null
foreach ($k in $lines.Keys) {
    $text = $lines[$k] -replace '\s*\|\s*', ' '
    $raw = Join-Path $tmp "$k.wav"
    # sherpa-onnx logs to stderr, which PowerShell would take for an error
    $ErrorActionPreference = 'Continue'
    & $Tts @args0 "--output-filename=$raw" $text 2>&1 | Out-Null
    $ErrorActionPreference = 'Stop'
    if (-not (Test-Path $raw)) { throw "sherpa-onnx made no audio for '$text'" }
    $dst = Join-Path (Resolve-Path $Out).Path "$k.wav"
    $was = [Clip]::Tidy($raw, ([regex]::Matches($lines[$k], '\|')).Count, $PauseMs, $dst)
    $note = if ($was) { "  (pause was $was)" } else { "" }
    "{0,-14} {1,6:N0} KB  {2}{3}" -f $k, ((Get-Item $dst).Length / 1KB), $text, $note
}
Remove-Item -Recurse -Force $tmp
