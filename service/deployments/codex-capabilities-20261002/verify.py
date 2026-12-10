from pathlib import Path
root = Path('D:/dev/apps/codex-gemini-bridge')
source = root / '.planning/codex-capabilities-20261002/live_acceptance.py'
code = source.read_text(encoding='utf-8')
code = code.replace('ROOT=HERE.parents[1]', "ROOT=Path('D:/dev/apps/codex-gemini-bridge')")
code = code.replace("127.0.0.1:18791", "127.0.0.1:18787")
exec(compile(code, str(source), 'exec'), {'__file__':__file__, '__name__':'__main__'})
