@echo off
setlocal
chcp 65001 >nul
title git-tidy - dev

rem 切到脚本所在目录，确保从任意位置双击或调用都能找到 package.json
cd /d "%~dp0"

rem 1) 依赖检查
where npm >nul 2>nul
if errorlevel 1 (
  echo [git-tidy] 未找到 npm，请先安装 Node.js 并确认已加入 PATH。
  pause
  exit /b 1
)

if not exist "node_modules" (
  echo [git-tidy] 未发现 node_modules，先执行 npm install …
  call npm install
  if errorlevel 1 (
    echo [git-tidy] npm install 失败，请查看上方输出。
    pause
    exit /b 1
  )
)

rem 2) 端口检查：vite 使用 strictPort 1420，已有实例时直接给出提示
netstat -ano | findstr ":1420" | findstr "LISTENING" >nul 2>nul
if not errorlevel 1 (
  echo [git-tidy] 端口 1420 已被占用，可能已有一个开发实例在运行。
  echo [git-tidy] 请先关闭已打开的 git-tidy 窗口后再试。
  pause
  exit /b 1
)

echo [git-tidy] 正在启动桌面应用：npm run tauri dev …
call npm run tauri dev

if errorlevel 1 (
  echo.
  echo [git-tidy] 启动失败或异常退出，错误信息见上方。
  pause
)
endlocal
