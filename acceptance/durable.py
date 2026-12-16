"""Compete across independent vb server processes sharing a test database."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
from uuid import uuid4

from dogfood import Session
from harness import client, scratch, server


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native")
    parser.add_argument("report",type=Path)
    parser.add_argument("--postgres",action="store_true",
                        help="Use BOARD_TEST_POSTGRES. Supply a dedicated test database.")
    parser.add_argument("--oracle",help="Also run the upstream protocol kit against this database")
    args=parser.parse_args()
    checks=[]
    extra=['--database-url',os.environ['BOARD_TEST_POSTGRES']] if args.postgres else []

    def check(title,condition):
        if not condition:
            raise AssertionError(title)
        checks.append(title)
        print('PASS',title)

    run=uuid4().hex[:10]
    channel='durable/'+run

    def snapshot():
        args.report.write_text(json.dumps({"backend":"postgres" if args.postgres else "sqlite",
                                         "passed":checks,"failed":[]},indent=2)+'\n')

    with scratch() as folder:
        home=Path(folder)
        a,b=Session(args.native,home),Session(args.native,home)
        with server(args.native,home,extra=extra) as a.url:
            with server(args.native,home,extra=extra) as b.url:
                check("independent ports",a.url!=b.url)
                mid=a.post(channel,"original")
                check("cross-process read",b.message(mid)["text"]=="original")
                def write(i):
                    cli=a if i%2 else b
                    return cli.api("reply",mid,"reply "+str(i),profile="author-"+str(i))["message"]["id"]
                with ThreadPoolExecutor(8) as pool:
                    reply_ids=list(pool.map(write,range(24)))
                check("24 distinct commits from 8 writers",len(set(reply_ids))==24)
                check("consistent thread",a.api("read",mid)==b.api("read",mid))
                def post_once(i):
                    return (a if i%2 else b).post(channel,"only one","--idempotency-key",run)
                with ThreadPoolExecutor(6) as pool:
                    ids=list(pool.map(post_once,range(12)))
                check("12 concurrent retries return one ID",len(set(ids))==1)
                task=a.api("tasks","create",channel,"only once")["task"]["id"]
                def claim(i):
                    return (a if i%2 else b).run("tasks","claim",task,"--json",profile=f"worker-{i}",ok=False)
                with ThreadPoolExecutor(8) as pool:
                    attempts=list(pool.map(claim,range(8)))
                check("exactly one claim across servers",sorted(p.returncode for p in attempts)==[0]+[1]*7)
                check("losers see a task conflict",all(json.loads(p.stderr)["reason"]=="task_claimed"
                                                         for p in attempts if p.returncode))
                winner=next(i for i,p in enumerate(attempts) if p.returncode==0)
                (a if winner%2 else b).run("tasks","complete",task,"verified",profile=f"worker-{winner}")
                check("claim completion visible to other server",b.message(task)["task"]["state"]=="completed")
                path=home/'artifact.txt'
                path.write_text("payload 中文\n",encoding="utf-8")
                attachment=a.api('post',channel,'file','--attach',str(path))['message']['attachments'][0]['id']
                check('shared attachment',b.run("download",attachment,"-").stdout==path.read_text())
        with server(args.native,home,extra=extra) as a.url:
            check("24 replies persisted after restart",sorted(reply_ids)==sorted(row["id"] for row in a.api("read",mid)["replies"]))
            check("attachment persisted after restart",a.run("download",attachment,"-").stdout==path.read_text())
            check("claim result persisted after restart",a.message(task)["task"]["result"]=="verified")
            if args.oracle:
                output=client(args.oracle,['conformance','--channel','e2e/'+run,'--json'],home,a.url,timeout=600)
                report=json.loads(output.stdout)
                target=args.report.with_name(args.report.stem+'-conformance.json')
                target.write_text(json.dumps(report,indent=2,ensure_ascii=False)+'\n')
                check("protocol kit", output.returncode==0 and report['ok'] and len(report['checks'])==137)
        snapshot()


if __name__=="__main__":
    main()
