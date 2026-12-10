// Author: Liz
use crate::{
    error::{AppError, AppResult},
    models::ai::{AiToolDefinition, RiskLevel},
    validation::required_text,
};

pub(super) fn tool_definitions() -> Vec<AiToolDefinition> {
    [
        (
            "terminal.list",
            "列出终端",
            "读取当前终端运行态摘要",
            RiskLevel::Low,
            false,
        ),
        (
            "terminal.write",
            "写入终端",
            "向指定运行终端写入输入",
            RiskLevel::High,
            true,
        ),
        (
            "terminal.open",
            "打开终端",
            "打开保存的会话或本地终端",
            RiskLevel::Medium,
            true,
        ),
        (
            "terminal.read",
            "读取终端",
            "读取运行终端的最近或增量输出",
            RiskLevel::Low,
            false,
        ),
        (
            "terminal.close",
            "关闭终端",
            "关闭指定运行终端",
            RiskLevel::Medium,
            true,
        ),
        (
            "sessions.list",
            "列出会话",
            "读取保存的会话树",
            RiskLevel::Low,
            false,
        ),
        (
            "sessions.save",
            "保存会话",
            "新增或更新 SSH/Local/RDP 会话配置",
            RiskLevel::Medium,
            false,
        ),
        (
            "ssh.upload",
            "SSH 上传",
            "通过 SSH 连接的 SFTP 子系统上传本地文件或目录",
            RiskLevel::Medium,
            false,
        ),
        (
            "ssh.download",
            "SSH 下载",
            "通过 SSH 连接的 SFTP 子系统下载远程文件或目录",
            RiskLevel::Low,
            false,
        ),
        (
            "sftp.upload",
            "SFTP 上传",
            "上传本地文件到远程路径",
            RiskLevel::Medium,
            false,
        ),
        (
            "sftp.download",
            "SFTP 下载",
            "下载远程文件到本地路径",
            RiskLevel::Low,
            false,
        ),
        (
            "ftp.upload",
            "FTP 上传",
            "通过已保存 FTP 连接上传本地文件或目录",
            RiskLevel::Medium,
            false,
        ),
        (
            "ftp.download",
            "FTP 下载",
            "通过已保存 FTP 连接下载远程文件或目录",
            RiskLevel::Low,
            false,
        ),
        (
            "transfer.list",
            "列出传输任务",
            "读取传输任务列表",
            RiskLevel::Low,
            false,
        ),
        (
            "ssh.execute",
            "执行 SSH 命令",
            "通过保存连接复用 zTerm 认证执行非交互脚本",
            RiskLevel::High,
            true,
        ),
    ]
    .into_iter()
    .map(
        |(id, title, description, risk_level, requires_confirmation)| AiToolDefinition {
            id: id.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            risk_level,
            requires_confirmation,
        },
    )
    .collect()
}

pub(super) fn tool_definition(tool_id: &str) -> AppResult<AiToolDefinition> {
    let tool_id = required_text("工具 ID", tool_id)?;
    tool_definitions()
        .into_iter()
        .find(|tool| tool.id == tool_id)
        .ok_or_else(|| AppError::validation(format!("不支持的 AI 工具: {tool_id}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_active_mcp_backed_tools_are_registered() {
        for id in [
            "workspace.list",
            "workspace.save",
            "tool.open",
            "terminal.split",
            "terminal.focus",
            "settings.get",
            "sessions.delete",
            "sftp.delete",
            "history.clear",
            "transfer.delete",
            "zterm.context",
            "zterm.search",
        ] {
            assert!(
                tool_definition(id).is_err(),
                "removed tool {id} must be rejected"
            );
        }
        assert_eq!(tool_definitions().len(), 15);
        for id in [
            "sessions.list",
            "sessions.save",
            "ssh.execute",
            "ssh.upload",
            "ssh.download",
            "sftp.upload",
            "sftp.download",
            "ftp.upload",
            "ftp.download",
            "transfer.list",
            "terminal.list",
            "terminal.open",
            "terminal.read",
            "terminal.write",
            "terminal.close",
        ] {
            assert!(tool_definition(id).is_ok(), "active tool {id} must exist");
        }
    }
}
