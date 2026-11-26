# 发布到自己的更新渠道

更新包放在阿里云 OSS 上，应用内置的更新地址指向它。每次发布的流程是：构建并签名 → 暂存 → 生成清单 → 上传并验证。

```
Mac（持有私钥）                                     Windows（不接触私钥）
├── make release-macos   构建并签名 macOS 更新包      └── 构建 exe 和安装包，拷回 Mac
├── make release-windows 打包 Windows 更新包并签名
└── make release-publish 生成清单、上传、匿名读回验证
```

## 一次性准备

### 签名密钥

在 Mac 上执行，会要求输入并确认一个口令：

```bash
mkdir -p ~/.config/cursor-byok && chmod 700 ~/.config/cursor-byok
npm --prefix apps/desktop exec tauri -- signer generate -w ~/.config/cursor-byok/updater-private.key
```

- 私钥文件全文和口令存一份到密码管理器。丢了它们，就再也无法给已安装的客户端发更新。
- 公钥写在 `apps/desktop/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。运行 `python3 support/release/release.py keycheck`，不一致时它会直接打印应该填的值。
- 不想要口令的话，在命令里加 `--ci`，生成不带口令的密钥，之后构建时不需要再输入任何东西。
- 私钥不要放进仓库目录、聊天记录或阿里云。这个目录里有 AI 代理在读写文件。

### 用开发者证书签名并公证（可选）

没有这一节的内容时，macOS 应用只做 ad-hoc 签名，在别的 Mac 上第一次打开需要手动放行。放上材料后，`make release-macos` 会用 Developer ID 签名、提交 Apple 公证并把票据装订进应用和 DMG，之后第一次打开就能直接打开。

```
signing/                        # 已被 .gitignore 忽略，绝不提交
├── build.keychain-db           # 专用钥匙串，里面是 Developer ID Application 证书和私钥
├── keychain.password           # 这个钥匙串的密码
└── notary.env                  # 公证凭据：APPLE_ID、APPLE_APP_SPECIFIC_PASSWORD、APPLE_TEAM_ID
```

工具只在进行构建的那段时间里解锁这个钥匙串、把它临时加进钥匙串搜索列表，构建结束后恢复原状并重新锁上。身份从钥匙串里自动查找，不需要写死名字；`notary.env` 缺失时只签名、不公证。环境里已经设置了 `APPLE_SIGNING_IDENTITY` 时，以环境里的为准。

这张证书签过的所有应用共用它的信誉：证书一旦失效或被吊销，这些应用在用户电脑上都会打不开。用公司的证书签新应用之前，先确认已经获得批准。

### OSS

1. 新建 bucket `cursor-byok`（华南1 广州）。新 bucket 默认开启"阻止公共访问"，它优先于读写权限：先在 bucket 的"权限控制"里把它关掉，再把读写权限设为**公共读**。只改读写权限的话，匿名访问仍然返回 403。bucket 里只有公开的安装包。
2. 建一个 RAM 用户，只授予这个 bucket 的读写权限，为它创建 AccessKey。
3. bucket 名和地域决定了应用里的更新地址：`tauri.conf.json` 的 `plugins.updater.endpoints` 和 `apps/desktop/src-tauri/src/update/mod.rs` 里的 `PORTABLE_UPDATE_ENDPOINT`。换 bucket 或地域时两处一起改。

### 上传用的凭据和依赖

AccessKey 通过环境变量提供，不写进任何文件：

```bash
export OSS_ACCESS_KEY_ID=...
export OSS_ACCESS_KEY_SECRET=...
pip3 install oss2 cryptography
```

`oss2` 用于上传，`cryptography` 用于在生成清单前验证签名。

## 每次发布

1. **改版本号并写发布说明。** `apps/desktop/package.json`、`package-lock.json`（两处）、`src-tauri/Cargo.toml`、`tauri.conf.json`、`Cargo.lock` 里的桌面版本保持一致，并新建 `.github/release-notes/<版本>.md`，首行是 `# Cursor BYOK v<版本>`。这份文件的内容会作为更新说明写进清单。版本号只能递增。
2. **macOS。** 在 Mac 上执行 `make release-macos`。它会先确认本地私钥和 `tauri.conf.json` 里的公钥是同一对，再构建、签名（有开发者证书时还会公证，要等 Apple 审核，通常几分钟），最后检查产物的签名，结果暂存到 `target/publish/<版本>/`。
3. **Windows。** 在 Windows 上构建，这一步不需要私钥：

   ```bat
   powershell -NoProfile -ExecutionPolicy Bypass -File support\release\build-windows.ps1
   ```

   脚本按 `apps/desktop/package.json` 的版本构建，先清掉 `target\release\bundle\nsis` 里的旧安装包，再执行 `npm run tauri:build -- --bundles nsis --config ../../support/release/windows-build.json`，最后打印 exe 和安装包的路径与 SHA-256。依赖没装过时先在 `apps/desktop` 里执行一次 `npm ci`。

   把 `target\release\cursor-byok-desktop.exe` 和 `target\release\bundle\nsis\*-setup.exe` 拷回 Mac，然后执行：

   ```bash
   make release-windows WINDOWS_EXE=/path/cursor-byok-desktop.exe WINDOWS_SETUP=/path/to/setup.exe
   ```

   它会把 exe 和两个许可文件打成 zip，并在 Mac 上签名。
4. **发布。** 先看会上传什么，再正式上传：

   ```bash
   python3 support/release/release.py plan --dir target/publish
   make release-publish
   ```

   这两步都会先根据暂存的产物重新生成 `latest.json` 和 `portable-latest.json`，并用应用里的公钥验证每个包的签名；签名对不上就直接停下。上传完成后，工具会以匿名方式把每个文件读一遍，确认公开可访问。
5. **介绍页和教程。** 两个平台都发布后，按下面"介绍页和教程"一节改下载链接、重新截图、部署。

**macOS 和 Windows 可以分两次发布。** 比如先在这台 Mac 上发 macOS 部分，等 Windows 的文件到了再发剩下的。每次都是同一条 `make release-publish`：同一个版本下，已经在 OSS 上且内容没变的文件会被跳过，只上传新文件。Windows 的 exe 和安装包必须拿回持有私钥的 Mac 上签名（上一节的第 3 步），因为私钥不应该拷到别的机器。

三个 `make` 命令背后都是 `support/release/release.py`，它每做一步会打印一行以 `==>` 开头的进度。

`make release-macos` 和 `make release-windows` 从环境变量 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` 读取私钥口令，不会弹出来询问。密钥没有口令就什么都不用设；有口令的话，运行前先执行 `export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=...`。

DMG 的生成要用到桌面会话（Finder 负责摆放图标），在终端里正常运行即可；在没有桌面的环境下可以加 `MACOS_INSTALLER=` 跳过 DMG，只生成更新包。

Tauri 只有在被明确要求时才给 macOS 应用签名，所以工具总是会指定一个身份：有 `signing/` 材料时用其中的 Developer ID，否则用 `-`（ad-hoc），保证应用包被完整封印、能被系统校验。

## 在别的 Mac 上安装

- 支持 Apple Silicon（M 系列芯片）和 macOS 11 及以上。Intel Mac 不能运行这个包。
- **用开发者证书签名并公证过的包，第一次就能直接打开。**
- 只做了 ad-hoc 签名的包没有经过 Apple 公证，**第一次打开会被系统拦下**，提示无法验证开发者。这时打开"系统设置 → 隐私与安全性"，在"安全性"一栏点"仍要打开"，之后就能正常打开。用终端也可以：`xattr -dr com.apple.quarantine "/Applications/Cursor BYOK.app"`。

## 介绍页和教程

`site/` 是软件介绍页，手写的静态文件，没有构建步骤。`apps/docs/` 是使用教程，基于 Next.js，构建成静态文件。两者都部署在 `jianyun-idc` 上，教程在介绍页的 `docs/` 路径下面：

```
https://agent.yichuxue.com/cursor-byok/            # 介绍页，主入口
https://agent.yichuxue.com/cursor-byok/docs/       # 使用教程，按浏览器语言进入中文或英文
http://103.117.136.182:8089/                       # 备用入口，下面两个路径相同
```

应用侧栏的"使用教程"打开的就是教程地址，它写在 `apps/desktop/src/shell/AppLayout.tsx` 里，换域名时两处一起改。

```
site/                                       # 行数含空行
├── index.html                              # 内容与结构；下载链接和"当前版本"是没有 JavaScript 时的后备
├── styles.css                              # 895 行：样式，浅色和深色跟随系统
├── main.js                                 # 滚动显现、导航底边、标出当前系统，并按更新清单填写当前版本和安装包地址
├── assets/                                 # 17 个文件，616 KB：截图（WebP，浅色和深色各一套）、图标、字体
└── tools/                                  # 只在本机用，不部署
    └── icons.mjs                           # 60 行：从 @iconify/json 生成 assets/icons.svg
apps/docs/                                  # 行数含空行，改法见其中的 README.md
├── content/docs/                           # 1057 行：教程正文，6 篇，中文 .mdx 和英文 .en.mdx 各一版
├── app/[lang]/docs/                        # 61 行：页面与布局
├── lib/                                    # 98 行：内容源、站点地址、导航
├── public/                                 # 11 个文件，428 KB：logo、分享图、教程截图
└── next.config.mjs                         # 37 行：静态导出和部署地址
support/screenshots.mjs                     # 279 行：用桌面端的演示构建截界面图，介绍页和教程的截图都由它生成
```

每次发布后：

1. 介绍页不需要为新版本改 HTML。`site/main.js` 读取 `latest.json`（macOS）和 `portable-latest.json`（Windows）里的版本号，拼出 DMG 和 Setup 的地址。清单里的 `url` 是应用内更新包，不是给访客下载的安装包。没有 JavaScript 时，页面仍使用 `site/index.html` 里写死的上一版链接。
2. 教程里的安装说明（系统要求、签名情况、更新方式）如果变了，中英文两版一起改。
3. 界面有变化就重新截图：`node support/screenshots.mjs`。它需要本机装有 Google Chrome。
4. 部署：

   ```bash
   npm --prefix apps/docs run build
   rsync -rlp --exclude .DS_Store --exclude tools/ site/ jianyun-idc:/root/app/cursor-byok/
   rsync -rlp --delete apps/docs/out/ jianyun-idc:/root/app/cursor-byok/docs/
   ssh jianyun-idc 'rsync -a --delete /root/app/cursor-byok/ /var/www/cursor-byok/'
   ```

`/root/app/cursor-byok` 是服务器上的原件，教程在它的 `docs/` 子目录里。nginx 的 worker 读不到 `/root` 下的文件，所以实际服务的是同步到 `/var/www/cursor-byok` 的副本，改完原件要同步一次。对应的 nginx 配置有两处：`/etc/nginx/sites-available/cursor-byok` 是 8089 端口的独立站点，`orca-agent` 里的 `location ^~ /cursor-byok/` 是 `agent.yichuxue.com` 下的路径。改 nginx 配置时先备份，`nginx -t` 通过后再 reload。

截图用的是桌面端演示构建里的模拟数据。

## OSS 上的结构

```
oss://cursor-byok/
├── latest.json                               # macOS 更新清单；地址固定，每次不缓存
├── portable-latest.json                      # Windows 更新清单；地址固定，每次不缓存
└── <版本>/                                    # 发布后不再变化，长期缓存
    ├── cursor-byok-<版本>-macos-aarch64.app.tar.gz
    ├── cursor-byok-<版本>-macos-aarch64.app.tar.gz.sig
    ├── cursor-byok-<版本>-macos-arm64.dmg
    ├── cursor-byok-<版本>-windows-amd64.zip
    ├── cursor-byok-<版本>-windows-amd64.zip.sig
    └── cursor-byok-<版本>-windows-x64-setup.exe
```

## 注意

- **已经发出去的文件不能换掉。** 客户端会长期缓存一个版本的文件，所以工具只在 OSS 上没有这个文件、或者内容和线上一模一样时才上传；内容不一样会拒绝。确实要换就升版本号，`--force` 只留给还没被任何人下载过的特殊情况。
- **更新地址和公钥是构建时写进应用的。** 改动之后必须重新构建，并让已安装的客户端重装一次，之后的自动更新才走新地址。
- Intel Mac 需要加 `MACOS_TARGET=x86_64-apple-darwin`，这条路径还没有实际跑过。
