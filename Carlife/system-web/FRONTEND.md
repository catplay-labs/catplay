# LynxAir 静态控制台

本目录前端仅包含本地 HTML、CSS 和 JavaScript。系统 Web 服务提供三页与 `/assets/`，页面资源不经过 CarLife 进程。使用浏览器系统字体，无框架、CDN、网络字体或图片资源。测试数据只在 `tests/frontend/` 生成的独立 fixture 中出现。

## 页面与接口

- `/`、`/system/`：主程序状态、设备概况、当前与待生效名称、固定身份；系统详情折叠。使用 `GET /system/api/status`、`POST /system/api/name`、`POST /system/api/app/{start,stop,restart}`、`POST /system/api/{reboot,reset-app,factory-reset}`。固定设备名与标识完全取后端数据。名称仅允许 1–32 个非全空白的可打印 ASCII 字符，保存后下次启动生效。
- `/carlife/`：手机→盒子、盒子→HU 两张状态卡，音频/麦克风计数，按键/触控、高级音频与 USB/TCP 参数，CH4/CH5、HUD、主动 5 秒 CH5 录音。使用现有 `/carlife/api/status`、`/carlife/api/config` 与 `/carlife/api/diag/{ch4_ch5_duplex,test_hud,record_ch5.wav}`。保留完整配置提交语义，但只编辑 CarLife 参数；配对目录只读，密码和网络字段不展示。系统诊断链接统一指向系统页，不请求旧应用诊断包或恢复接口。
- `/system/diagnostics/`：普通/详细临时采集、停止、时间点标记、系统诊断包下载；来源缺失与截断、最近关键错误、折叠原始日志。使用 `/system/api/diagnostics/{status,start,stop,mark,bundle.tar.gz}` 与 `/system/api/logs?source=app|kernel|system`。

系统页通过 `POST /system/api/wifi-password` 提交 `password`，保存成功后清空两次输入，下次启动设备生效。系统和 CarLife 配置接口均不回显密码。提交其他 CarLife 参数时省略密码会保留原值。

所有 POST 带 `X-P2L-Control: 1` 和 JSON 请求体。普通请求超时 6 秒，系统操作提交 12 秒、硬件测试 16 秒、文件下载 30 秒，超时覆盖响应体读取。前端只向同源接口请求数据。

CarLife 页的音频测试共用 `POST /carlife/api/diag/ch4_ch5_duplex`。`{}` 保留原双向测试。`mode` 为 `media_mic` 时，同时测试 CH3 媒体和 CH5 麦克风。各阶段的 `last_pcm_ms` 从本阶段开始计时，无包时为空。写出包数和麦克风 RMS 都无法确认车机是否播放了测试音。

开始 `media_mic` 测试前请先暂停音乐。每轮由页面用 `crypto.getRandomValues` 生成新的 128 位随机标识。开始请求形如 `{"mode":"media_mic","probe_id":"…"}`，「停止测试」和重试均发送 `{"mode":"cancel","probe_id":"…"}`，复用本轮标识。两类请求都要求 `probe_id` 为非全空白字符串，最多 64 字节。标识与当前测试不符时停止请求返回 409，不会中断其他页面的测试。

停止接口返回 200 和 `{"stop_requested":true}` 表示已请求停止。页面等待原请求结束后才恢复操作，并保留原请求的失败原因。隐藏页面会中止浏览器请求，已进入主程序的测试仍可能继续。

页面仅在可见时轮询；隐藏或关闭后清除定时器并中止未完成请求，恢复可见后继续按需读取。系统页不请求 CarLife API。CarLife API 不可用时禁用配置与硬件操作，保留页面系统入口和最后成功读取时间；首次打开时可展示 `system/api/status.carlife_snapshot.status`，并按 `updated_monotonic_ms` 标明陈旧快照的保存时刻。系统来源在应用停止后仍可下载。请求错误不被当作崩溃证据；状态缺失不填零、不显示健康结论。

开始/停止/重启主程序及设备重启，提交后继续核对实际状态。应用重启需要运行状态及 generation 或 PID 变化；设备重启需要 boot ID 变化。采集开始/停止若返回 202，继续读回目标 active/detailed 状态后才显示完成。恢复参数的 202 仅显示已受理、尚未确认；恢复出厂的重启只能确认启动变化，仍提示检查名称与配对。破坏性操作通过一次确认说明影响并建议先下载诊断包。

`started_ms` 和 `expires_ms` 按 Unix epoch 毫秒显示。日志与状态插入使用 `textContent` 或节点 API，无 HTML 字符串注入；不使用 localStorage 缓存状态。密码、PIN、原始视频与认证材料必须由系统/应用 API 在外部边界脱敏，前端不展示配置原文。

## 本地验证

无需安装依赖：

```sh
node --test Carlife/system-web/tests/frontend/console.test.cjs
```

测试覆盖音频测试时序、分阶段统计、停止与互斥、名称边界、fetch/HTTP/JSON 失败、请求及响应体超时、控制请求头、离线与硬件禁用、确认取消、实际按钮的 202 处理中状态、应用重启代际确认、采集读回确认、名称精确提交、系统与应用隔离、陈旧快照、来源缺失/截断、HTML 注入与静态资源约束。

生成明确标注测试数据的离线布局 fixture，并用本机已安装 Edge 的调试管道渲染（不启动 HTTP 服务，不访问设备或在线应用）：

```sh
node Carlife/system-web/tests/frontend/layout-fixtures.cjs /tmp/lynxair-layout
node Carlife/system-web/tests/frontend/render-layout.cjs /tmp/lynxair-layout
```

布局脚本检查三页的 360、390、1280 像素宽度，另检查 CarLife 停止按钮、分阶段结果、手机高级区域全部展开和应用离线场景。产物为截图与 `layout-report.json`；检查横向溢出和可见按钮、输入、选择器及导航链接至少 44px 高。

未验证：真机 Safari、实际系统后端、应用停止/崩溃/SIGSTOP、重启/恢复结果、真实车机音视频、实体 USB/TCP 与录音。构建与硬件操作由父会话完成；此交付不声称原 CarPlay 输出已测试。
