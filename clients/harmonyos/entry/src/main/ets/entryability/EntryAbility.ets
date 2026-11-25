import { AbilityConstant, UIAbility, Want } from '@kit.AbilityKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { window } from '@kit.ArkUI';

const DOMAIN: number = 0x0001;
const TAG: string = 'EntryAbility';

export default class EntryAbility extends UIAbility {
  private mainWindow: window.Window | null = null;

  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    hilog.info(DOMAIN, TAG, 'EntryAbility onCreate');
    AppStorage.setOrCreate('abilityContext', this.context);
  }

  onDestroy(): void {
    hilog.info(DOMAIN, TAG, 'EntryAbility onDestroy');
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    hilog.info(DOMAIN, TAG, 'EntryAbility onWindowStageCreate');
    windowStage.getMainWindow().then((win: window.Window) => {
      this.mainWindow = win;
      AppStorage.setOrCreate('mainWindow', win);
    }).catch((err: Error) => {
      hilog.warn(DOMAIN, TAG, 'getMainWindow failed: %{public}s', err.message);
    });

    windowStage.loadContent('pages/Index', (err) => {
      if (err && err.code) {
        hilog.error(DOMAIN, TAG, 'Failed to load pages/Index. code=%{public}d, msg=%{public}s', err.code, err.message);
        return;
      }
      hilog.info(DOMAIN, TAG, 'Succeeded in loading pages/Index');
    });
  }

  onWindowStageDestroy(): void {
    this.mainWindow = null;
  }
}
