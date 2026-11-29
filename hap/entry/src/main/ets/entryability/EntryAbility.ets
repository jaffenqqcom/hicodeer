import 'libcore.so';
import { BridgePlugin, LazyPlugin, MainPageRouteName, NativeAbility } from '@ohos-rs/ability';
import { CursorPlugin } from '@ohos-rs/ability-plugin-cursor';
import { FilePickerPlugin } from '@ohos-rs/ability-plugin-filepicker';
import { PinchPlugin } from '@ohos-rs/ability-plugin-pinch';
import { FileDropInPlugin } from '@ohos-rs/ability-plugin-filedropin';
import { FileLaunchPlugin } from '@ohos-rs/ability-plugin-filelaunch';
import { FileTrashPlugin } from '@ohos-rs/ability-plugin-filetrash';
import { OpenBySysPlugin } from '@ohos-rs/ability-plugin-openbysys';
import { ImePlugin } from '@ohos-rs/ability-plugin-ime';
import { UrlPlugin } from '@ohos-rs/ability-plugin-url';
import { PlayNotificationPlugin } from '@ohos-rs/ability-plugin-play-notification';
import { PermissionPlugin } from '@ohos-rs/ability-plugin-permission';
import { Want, AbilityConstant, ConfigurationConstant, wantAgent, WantAgent } from '@kit.AbilityKit';
import { backgroundTaskManager } from '@kit.BackgroundTasksKit';
import common from '@ohos.app.ability.common';
import hilog from '@ohos.hilog';
import window from '@ohos.window';
import * as Setup from './Setup';

// EntryAbility：鸿蒙 Ability 生命周期入口。
// moduleName 与 native 库名一致（libcore.so），NativeAbility 基类负责把窗口/surface/IME/
// 生命周期事件经 NAPI 路由到 Rust 侧（crates/zed 的 #[ability] openharmony_app 入口）。
// defaultPage=false: the home directory is resolved here first (see prepareHomeDirectory),
// and the main page is loaded explicitly afterwards; the base class must not load it twice.
// loadMode='sync'：同步加载 native 模块，避免默认页动态 import 导致黑屏（无错误日志）。
// bridgePlugins：注册 ArkTS 侧能力插件，与 Rust 侧 app.register_plugin 声明一一对应。
// 单一共享的 fileLaunch 实例：onCreate/onNewWant 触发后需引用它，且插件安装前可能先收到 want。
const fileLaunch = new FileLaunchPlugin();

const DOMAIN: number = 0x0001;
const TAG: string = 'EntryAbility';

// Feature switch for the home directory flow: when true, the setup page asks for
// a data folder before the native module loads. When false, launch straight into
// the editor and let Rust fall back to the app sandbox data root. This build
// ships with the picker off.
const SHOW_HOME_PICKER: boolean = false;

export default class EntryAbility extends NativeAbility {
  public moduleName: string = 'core';
  public defaultPage: boolean = false;
  public loadMode: 'sync' | 'async' = 'sync';
  public bridgePlugins: LazyPlugin[] = [
    new LazyPlugin((): BridgePlugin => new CursorPlugin()),
    new LazyPlugin((): BridgePlugin => new FilePickerPlugin()),
    new LazyPlugin((): BridgePlugin => new PinchPlugin()),
    new LazyPlugin((): BridgePlugin => new FileDropInPlugin()),
    new LazyPlugin((): BridgePlugin => fileLaunch),
    new LazyPlugin((): BridgePlugin => new FileTrashPlugin()),
    new LazyPlugin((): BridgePlugin => new OpenBySysPlugin()),
    new LazyPlugin((): BridgePlugin => new ImePlugin()),
    new LazyPlugin((): BridgePlugin => new UrlPlugin()),
    new LazyPlugin((): BridgePlugin => new PlayNotificationPlugin()),
    new LazyPlugin((): BridgePlugin => new PermissionPlugin()),
  ];

  // Whether a continuous task is held right now. The system shows a notification
  // for the task's whole lifetime, so it is only requested while backgrounded.
  private keepsBackgroundTask: boolean = false;

  // 冷启动：系统带 want（含要打开的文件 URI）启动。必须先让基类完成会话初始化，
  // 再把 want 交给 fileLaunch 处理（若插件尚未 onInstall，会在内部暂存）。
  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    // Defer loading libcore until the home directory is resolved: module.init runs
    // launch_app -> start_zed_main, which must already know the user's data root.
    this.holdNativeLoad();
    super.onCreate(want, launchParam);
    // Declare that the app follows the system dark/light mode. Without this the configuration
    // forwarded to Rust only ever reports "not set", so the theme never tracks the system.
    // Native module init is queued behind nativeLoadGate, so this lands before the init
    // context is read.
    try {
      this.context.setColorMode(ConfigurationConstant.ColorMode.COLOR_MODE_NOT_SET);
    } catch (error) {
      hilog.error(DOMAIN, TAG, 'setColorMode(COLOR_MODE_NOT_SET) failed: %{public}s', String(error));
    }
    fileLaunch.openFromWant(want);
  }

  onForeground(): void {
    super.onForeground();
    this.stopBackgroundKeepAlive();
  }

  onBackground(): void {
    super.onBackground();
    this.startBackgroundKeepAlive();
  }

  /**
   * Requests a continuous task once the app leaves the foreground, so agent
   * work keeps running while the window is gone.
   *
   * The task owns a system notification for as long as it is held, so it is
   * requested only while the app is in the background and released again on
   * return. This does not keep the screen on: OHOS exposes keep-screen-on at
   * the window level only. Failure is expected on devices that do not support
   * `taskKeeping`, so the request only logs.
   */
  private async startBackgroundKeepAlive(): Promise<void> {
    if (this.keepsBackgroundTask) {
      return;
    }
    try {
      const context = this.context as common.UIAbilityContext;
      const wantAgentInfo: wantAgent.WantAgentInfo = {
        wants: [
          {
            bundleName: context.abilityInfo.bundleName,
            abilityName: context.abilityInfo.name,
          },
        ],
        actionType: wantAgent.OperationType.START_ABILITY,
        requestCode: 0,
        actionFlags: [wantAgent.WantAgentFlags.UPDATE_PRESENT_FLAG],
      };
      const agent: WantAgent = await wantAgent.getWantAgent(wantAgentInfo);
      await backgroundTaskManager.startBackgroundRunning(
        context,
        backgroundTaskManager.BackgroundMode.TASK_KEEPING,
        agent,
      );
      this.keepsBackgroundTask = true;
    } catch (error) {
      hilog.warn(DOMAIN, TAG, 'background keep-alive unavailable: %{public}s', String(error));
    }
  }

  private async stopBackgroundKeepAlive(): Promise<void> {
    if (!this.keepsBackgroundTask) {
      return;
    }
    this.keepsBackgroundTask = false;
    try {
      await backgroundTaskManager.stopBackgroundRunning(this.context);
    } catch (error) {
      hilog.warn(DOMAIN, TAG, 'background keep-alive stop failed: %{public}s', String(error));
    }
  }

  // 已运行时再次收到打开请求（如文件管理器“打开方式”选 HiCodeer）。
  onNewWant(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    super.onNewWant(want, launchParam);
    fileLaunch.openFromWant(want);
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    this.prepareHomeDirectory(windowStage)
      .then((): void => {
        super.onWindowStageCreate(windowStage);
      })
      .catch((error: Error): void => {
        hilog.error(DOMAIN, TAG, 'prepareHomeDirectory failed: %{public}s', String(error));
        this.releaseNativeLoad();
        super.onWindowStageCreate(windowStage);
      });
  }

  /**
   * Resolves the user home directory before any native module loads. The gate is
   * released before `super.onWindowStageCreate` so the serial lifecycle queue
   * is never waiting on work that only the window-stage operation can finish.
   */
  private async prepareHomeDirectory(windowStage: window.WindowStage): Promise<void> {
    const context = this.context as common.UIAbilityContext;
    // Sandbox data root: skip the picker entirely, so no home directory is
    // reported and Rust falls back to the app sandbox.
    if (!SHOW_HOME_PICKER) {
      await windowStage.loadContentByName(MainPageRouteName);
      this.releaseNativeLoad();
      return;
    }
    const existing = await Setup.HomeDirectory.resolveExisting(context);
    if (existing !== '') {
      this.homeDirectory = existing;
    } else {
      await windowStage.loadContentByName(Setup.RouteName);
      const picked = await Setup.awaitSelection();
      if (picked === '') {
        hilog.error(DOMAIN, TAG, 'no home directory selected; keeping native load held');
        return;
      }
      this.homeDirectory = picked;
    }
    await windowStage.loadContentByName(MainPageRouteName);
    this.releaseNativeLoad();
  }
}
