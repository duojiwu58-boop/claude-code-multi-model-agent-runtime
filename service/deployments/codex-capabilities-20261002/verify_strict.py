from pathlib import Path
source=Path('D:/dev/apps/codex-gemini-bridge/.planning/codex-capabilities-20261002/strict_live.py')
code=source.read_text(encoding='utf-8').replace("p.parents[1]/'service/local-auth-token'", "Path('C:/ProgramData/ClaudeCodeBridge/local-auth-token')").replace('127.0.0.1:18791','127.0.0.1:18787')
exec(compile(code,str(source),'exec'),{'__file__':__file__,'__name__':'__main__'})
