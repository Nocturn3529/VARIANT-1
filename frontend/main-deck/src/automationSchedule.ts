import type {AutomationItem, AutomationTrigger} from "./automationStore";

export function automationDraft(item:AutomationItem|null) {
  const trigger=item?.trigger;
  return {
    name:item?.name ?? "", prompt:item?.prompt ?? "", triggerType:trigger?.type || "daily",
    originalTrigger:trigger, time:trigger?.time ?? "08:00", day:trigger?.day ?? "mon",
    seconds:String(trigger?.seconds ?? 3600), expr:trigger?.expr ?? "0 9 * * *",
    misfire:item?.misfire_policy ?? "latest",
  };
}
export type AutomationDraft=ReturnType<typeof automationDraft>;
const days=["sun","mon","tue","wed","thu","fri","sat"];
const calendar=["daily","weekdays","weekly"];

export function triggerError(trigger:AutomationTrigger):string {
  if(calendar.includes(trigger.type || "")) {
    if(!/^([01]\d|2[0-3]):[0-5]\d$/.test(trigger.time || ""))return "Choose a time for this schedule.";
    if(trigger.type==="weekly" && !days.includes(trigger.day || ""))return "Choose a day of the week.";
  }
  if(trigger.type==="interval" && (!Number.isSafeInteger(trigger.seconds) || Number(trigger.seconds)<60))return "Enter a whole number of seconds, at least 60.";
  if(trigger.type==="cron" && !trigger.expr?.trim())return "Enter a cron expression.";
  return "";
}

export function draftTrigger(draft:AutomationDraft):AutomationTrigger {
  const {triggerType:type,originalTrigger,time,day,seconds,expr}=draft;
  if(type==="weekly")return {type,day,time};
  if(type==="interval")return {type,seconds:Number(seconds)};
  if(type==="cron")return {type,expr:expr.trim()};
  if(calendar.includes(type))return {type,time};
  return {...originalTrigger};
}

// Preview calendar schedules using wall-clock dates, including local DST
// transitions. The backend owns cron parsing and interval start times.
export function nextCalendarTime(trigger:AutomationTrigger,now=new Date()):Date|null {
  if(!calendar.includes(trigger.type || "") || triggerError(trigger))return null;
  const [hour,minute]=trigger.time!.split(":").map(Number);
  for(let offset=0;offset<=7;offset++) {
    const due=new Date(now.getFullYear(),now.getMonth(),now.getDate()+offset,hour,minute);
    if(due<=now)continue;
    if(trigger.type==="weekdays" && [0,6].includes(due.getDay()))continue;
    if(trigger.type==="weekly" && days[due.getDay()]!==trigger.day)continue;
    return due;
  }
  return null;
}
