"use strict";
const MESSAGES = Object.freeze([
  { id: "kickoff", sender: "林小雨", email: "lin@example.invalid", date: "11 月 25 日", subject: "春季项目 · 周会纪要",
    body: "大家好，春季项目下一轮评审安排在周五。\n\n请在周四 17:00 前把各自负责的材料放到共享目录。待确认项是评审地点和现场演示顺序。" },
  { id: "design", sender: "陈远", email: "chen@example.invalid", date: "11 月 24 日", subject: "春季项目 · 演示安排",
    body: "演示预计十分钟。先看收件箱和搜索，随后展示草稿审批。\n\n我会先用虚构邮件检查流程，再准备现场电脑。" },
  { id: "schedule", sender: "项目办公室", email: "office@example.invalid", date: "11 月 22 日", subject: "会议室预约已确认",
    body: "会议室 302 在周五 14:00–15:00 已预留。\n\n如需远程连线，提前十分钟到场调试即可。" },
]);
