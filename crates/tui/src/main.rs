mod backend;
mod logging;
mod terminal;
mod ui;

use backend::Backend;
use logging::Logger;
use std::env;
use std::error::Error;
use std::io::{self, IsTerminal};
use std::num::NonZeroUsize;
use std::process;
use terminal::Exit;
use utils::dirs::AppDirs;

const HELP: &str = "Windai · 终端会话
用法  windai [--cache-size N]

  --cache-size N    空闲会话缓存上限，默认为 10，也可设置 WIND_TUI_CACHE_SIZE
  -h, --help        显示帮助

当前目录为工作空间。WIND_ROOT_DIR 指定数据目录，默认使用 ~/.windai。
输入 / 查看指令和快捷键，/help 查看帮助，/init 配置语言模型，/mods 管理 Mod 和模型，/logs 查看运行日志。";

fn cache_limit(
    mut args: impl Iterator<Item = String>,
    default: Option<String>,
) -> Result<Option<NonZeroUsize>, String> {
    let mut size = default.unwrap_or_else(|| "10".into());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--cache-size" => size = args.next().ok_or("--cache-size 缺少数值")?,
            _ => return Err(format!("未知选项 {arg}，请使用 --help 查看帮助")),
        }
    }
    size.parse()
        .map(Some)
        .map_err(|_| "缓存上限必须是正整数".to_string())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let Some(limit) = cache_limit(env::args().skip(1), env::var("WIND_TUI_CACHE_SIZE").ok())?
    else {
        println!("{HELP}");
        return Ok(());
    };
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("请在交互式终端中运行 Windai".into());
    }
    let logger = Logger::init()?;
    let backend = Backend::open(AppDirs::resolve(), &env::current_dir()?, limit).await?;
    if terminal::run(backend, logger).await? == Exit::Forced {
        process::exit(130);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_limit_precedence_and_validation() {
        let limit = |args: &[&str], env: Option<&str>| {
            cache_limit(args.iter().map(ToString::to_string), env.map(String::from))
        };
        assert_eq!(limit(&[], None).unwrap().unwrap().get(), 10);
        assert_eq!(limit(&[], Some("3")).unwrap().unwrap().get(), 3);
        assert_eq!(
            limit(&["--cache-size", "12"], Some("3"))
                .unwrap()
                .unwrap()
                .get(),
            12
        );
        assert!(limit(&["--cache-size", "0"], None).is_err());
        assert!(limit(&["--help"], None).unwrap().is_none());
    }
}
