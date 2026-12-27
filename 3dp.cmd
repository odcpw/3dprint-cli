@echo off
rem Windows entry point for the Rust conductor.
setlocal
set "HERE=%~dp0"
if not defined THREEDP_ROOT set "THREEDP_ROOT=%HERE%"
set "BIN=%HERE%rust-port\target\release\threedp-rs.exe"
if exist "%USERPROFILE%\.cargo\bin\cargo.exe" goto home_cargo
where cargo >nul 2>nul
if errorlevel 1 goto existing
set "CARGO=cargo"
goto build
:home_cargo
set "CARGO=%USERPROFILE%\.cargo\bin\cargo.exe"
:build
rem Resolve the pinned toolchain while keeping relative user paths unchanged.
pushd "%HERE%rust-port"
if errorlevel 1 goto build_failed
"%CARGO%" build --release --locked --quiet --features model-render --manifest-path "%HERE%rust-port\Cargo.toml" --bin threedp-rs --bin fmodeller-worker --bin fslicer-worker --bin gcode-summary
set "BUILD_EXIT=%ERRORLEVEL%"
popd
if not "%BUILD_EXIT%"=="0" goto build_failed
"%BIN%" %*
exit /b %ERRORLEVEL%
:existing
if exist "%HERE%rust-port\target\release\threedp-rs.exe" set "BIN=%HERE%rust-port\target\release\threedp-rs.exe"
if not exist "%BIN%" goto missing
"%BIN%" %*
exit /b %ERRORLEVEL%
:build_failed
echo {"schema":"3dp/1","contract_version":"1.1","command":null,"ok":false,"error":{"code":"environment_unavailable","message":"The Rust conductor could not be built."},"warnings":[],"recovery":[{"argv":["cargo","build","--locked"],"effect":"Read the build diagnostics on stderr."}],"meta":{"tool_version":"0.1.0","utc":"1970-01-01T00:00:00Z","deterministic":false}}
exit /b 3
:missing
echo {"schema":"3dp/1","contract_version":"1.1","command":null,"ok":false,"error":{"code":"environment_unavailable","message":"Cargo and a built Rust conductor are unavailable."},"warnings":[],"recovery":[{"argv":["cargo","build","--locked"],"effect":"Build the Rust conductor once on this host."}],"meta":{"tool_version":"0.1.0","utc":"1970-01-01T00:00:00Z","deterministic":false}}
exit /b 3
