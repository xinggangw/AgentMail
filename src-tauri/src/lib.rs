// AgentMail 共享库：GUI（agentmail-app）与 CLI（agentmail）共用的纯文件逻辑。
// 本库绝不触碰 IMAP/网络——只读写本地文件。

pub mod approval;
pub mod events;
pub mod folders;
pub mod log;
pub mod search;
pub mod settings;
pub mod store;
