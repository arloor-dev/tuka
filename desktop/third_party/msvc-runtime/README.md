# Tuka Windows x64 运行库

`x86_64/vcruntime140.dll` 是 Tuka 的应用本地依赖，供 `tuka.exe`、`win-ctl.exe`
和 `rg.exe` 共用。它是微软签名的原始发布版文件，不适用仓库的 MIT 许可。
使用或分发前请阅读 [LICENSE.txt](LICENSE.txt)。

- 来源：Visual Studio 2022 Build Tools 安装目录下的
  `VC\Redist\MSVC\14.44.35112\x64\Microsoft.VC143.CRT\vcruntime140.dll`
- 文件版本：`14.44.35211.0`，架构：AMD64，签名者：Microsoft Windows
- 完整性：[SHA256SUMS](SHA256SUMS)（路径相对于本目录）

`scripts/bundle-windows.ps1` 和 `release-windows.mjs --skip-build` 都使用仓库副本。
打包时检查散列，将 DLL 和许可说明复制到 `dist/Tuka/`，再检查包内 PE 的普通和
延迟导入。不根据构建机的 `System32` 或 `PATH` 判断依赖是否齐全。
Windows 自带的 UCRT 不随包分发。运行时通过 `LoadLibrary` 加载的依赖仍需实机验证。

## 更新

本地副本不会随系统的 VC++ Redistributable 更新。升级 MSVC 工具集或发布安全修复时，
从微软 `VC\Redist` 的 x64 发布目录选取与工具集兼容的版本，不要使用 `System32`
或 `debug_nonredist`。先用 `Get-AuthenticodeSignature` 确认签名有效且签名者为微软，
再原样替换文件，用 `Get-FileHash -Algorithm SHA256` 更新 `SHA256SUMS`，同步更新
本页来源和文件版本。重新打包后，在没有预装 VC++ 运行库的 Windows 上验证启动和工具调用。
