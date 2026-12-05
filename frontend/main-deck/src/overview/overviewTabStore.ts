import {createExternalStore} from "../state/createModuleStore";

export type OverviewTab = "inference" | "system" | "cloud" | "models";

const store = createExternalStore<{tab: OverviewTab}>({tab: "inference"});

export function selectOverviewTab(tab: OverviewTab): void {
  if (store.getState().tab !== tab) store.setState({tab});
}

export function useOverviewTab(): OverviewTab {
  return store.useStore().tab;
}
