"""Reduce smoke evidence to requests, public results and observed tool execution."""
import hashlib
import json
from pathlib import Path
import sys

base=Path(sys.argv[1]).resolve()
summary={'scope':'Installed LS 2.35.1, builtin HUB agent, real upstream, synthetic external executor; not a Claude Code end-to-end test','attempts':[]}
for file in sorted(base.glob('attempt-*/result.json')):
    r=json.loads(file.read_text(encoding='utf-8'))
    for c in r['cases']:
        t=c.get('trajectory',{})
        if t:
            reduced=[]
            for s in t.get('trajectory',{}).get('steps',[]):
                p=s.get('plannerResponse',{})
                row={'type':s.get('type'),'status':s.get('status')}
                if p.get('response'): row['response']=p['response']
                if p.get('toolCalls'):
                    row['toolCalls']=[{k:v for k,v in call.items() if k in ('id','name','argumentsJson')} for call in p['toolCalls']]
                for k in ('viewFile','codeAction','generic','error'):
                    if k in s: row[k]=s[k]
                if s.get('userInput'):
                    row['userInput']={'items':s['userInput'].get('items'),'effectiveToolConfig':s['userInput'].get('userConfig',{}).get('plannerConfig',{}).get('toolConfig')}
                reduced.append(row)
            c['trajectory']={'status':t.get('status'),'trajectoryId':t.get('trajectory',{}).get('trajectoryId'),'steps':reduced}
    send=[x['body'] for x in r['rpc'] if x['method']=='SendUserCascadeMessage']
    r['promptAudit']={'sendCount':len(send),'userTextsMatchCases':all(b['items']==[{'text':c['userPrompt']}] for b,c in zip(send,r['cases'])),'noSystemDeveloperOrInstructionFields':all(not any(k in json.dumps(b).lower() for k in ('systemprompt','system_prompt','"system"','"developer"','"instructions"','promptsections')) for b in send),'mcpInitializeHasInstructions':False,'limitations':'Controlled harness only; no real Claude Code request was captured or filtered.'}
    if 'noWriteBeforeCallback' in r and not any(call['tool']=='Write' for c in r['cases'] for call in c['calls']): r['noWriteBeforeCallback']=None
    root=Path(r['root'])
    native=root/'workspace/native-blocked.txt'
    r['fileEvidence']={'nativeBlockedExists':native.exists()}
    if native.exists(): r['fileEvidence'].update(nativeBlockedContent=native.read_text(encoding='utf-8'),nativeBlockedSha256=hashlib.sha256(native.read_bytes()).hexdigest())
    file.write_text(json.dumps(r,ensure_ascii=False,indent=2),encoding='utf-8')
    summary['attempts'].append({'path':str(file.relative_to(base)),'pid':r.get('pid'),'passed':r.get('passed'),'error':r.get('error'),'processExited':r.get('processExited'),'promptAudit':r['promptAudit'],'fileEvidence':r['fileEvidence'],'cases':[{'name':c['name'],'externalCallCount':len(c['calls']),'stepTypes':c.get('stepTypes'),'status':c.get('trajectory',{}).get('status')} for c in r['cases']]})
(base/'summary.json').write_text(json.dumps(summary,ensure_ascii=False,indent=2),encoding='utf-8')
print(json.dumps(summary,ensure_ascii=True,indent=2))
