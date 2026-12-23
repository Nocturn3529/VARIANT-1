import {lazy} from "react";
import {useClarificationState} from "../state/clarificationStore";
import {LazySurface} from "../ui/LazySurface";

const ClarificationForm = lazy(() => import("../deferred/destinations").then(module => ({default: module.ClarificationForm})));

export function ClarificationCard() {
  const state = useClarificationState();
  if (!state.pending && !state.error) return null;
  return <LazySurface label="Chat questions"><ClarificationForm state={state}/></LazySurface>;
}
