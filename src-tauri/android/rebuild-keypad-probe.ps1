$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

if (!$env:JAVA_HOME -or !$env:ANDROID_HOME) {
    throw 'Set JAVA_HOME to a JDK and ANDROID_HOME to an Android SDK with platform 36 and build-tools 35.0.0.'
}

$androidJar = Join-Path $env:ANDROID_HOME 'platforms/android-36/android.jar'
$d8 = Join-Path $env:ANDROID_HOME 'build-tools/35.0.0/d8.bat'
$classes = Join-Path $PSScriptRoot '../target-verify/keypad-probe'
New-Item -ItemType Directory -Path $classes -Force | Out-Null

& (Join-Path $env:JAVA_HOME 'bin/javac.exe') --release 8 -encoding UTF-8 `
    -classpath $androidJar -d $classes (Join-Path $PSScriptRoot 'ContinuumKeypadProbe.java')
& $d8 --min-api 26 --lib $androidJar --output (Join-Path $PSScriptRoot 'keypad-probe.jar') `
    (Join-Path $classes 'ContinuumKeypadProbe.class')
