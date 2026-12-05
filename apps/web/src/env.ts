// 桌面增强开关：唯一写入点在 main.tsx（isTauri 判断全工程仅此一处）。
// ESM live binding：main.tsx 启动时 setDesktopMode(true) 后，所有 import 方读到新值。
export let desktopMode = false;

export function setDesktopMode(value: boolean): void {
  desktopMode = value;
}
