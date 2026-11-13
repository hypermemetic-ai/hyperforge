#!/usr/bin/env bash
# tier: 1
# repos fork against a fake GitHub: plans until told, forks what is free, leaves
# what is already a fork of its source, refuses a name held for something else,
# and adds each fork to the destination's repos.
set -euo pipefail
PORT=$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')
export HF_GITHUB_API_URL=http://127.0.0.1:$PORT
source "$(dirname "$0")/../harness/lib.sh"
hf_spawn
TMP="$(mktemp -d -t v5daily-XXXXXX)"
cat > "$TMP/fake.py" <<'PY'
import json,sys
from http.server import BaseHTTPRequestHandler as B, HTTPServer
# src holds alpha, beta, gamma. dst holds beta (a fork of src/beta) and gamma (its own, no fork).
held={"dst/beta":{"fork":True,"parent":{"full_name":"src/beta"},"html_url":"https://x/dst/beta"},"dst/gamma":{"fork":False,"html_url":"https://x/dst/gamma"}}
posts=[]
class H(B):
    def log_message(s,*a): pass
    def out(s,c,o):
        b=json.dumps(o).encode(); s.send_response(c); s.send_header("Content-Length",str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_GET(s):
        if s.path=="/posts": return s.out(200,posts)
        if s.headers.get("Authorization")!="Bearer tok": return s.out(401,{"message":"bad credentials"})
        k=s.path[len("/repos/"):]
        if k in ("src/alpha","src/beta","src/gamma"): return s.out(200,{"private":k=="src/alpha"})
        if k in held: return s.out(200,held[k])
        s.out(404,{"message":"Not Found"})
    def do_POST(s):
        d=json.loads(s.rfile.read(int(s.headers["Content-Length"])))
        posts.append([s.path,d])
        if s.path=="/repos/src/alpha/forks" and d.get("organization")=="dst":
            held["dst/alpha"]={"fork":True,"parent":{"full_name":"src/alpha"},"html_url":"https://x/dst/alpha"}
            return s.out(202,{"html_url":"https://x/dst/alpha"})
        s.out(422,{"message":"bad"})
HTTPServer(("127.0.0.1",int(sys.argv[1])),H).serve_forever()
PY
python3 -I "$TMP/fake.py" "$PORT" & FAKE=$!
trap 'kill $FAKE; hf_teardown; rm -rf "$TMP"' EXIT
sleep 0.5
hf_cmd begin >/dev/null
hf_cmd orgs create name=src provider=github >/dev/null
hf_cmd orgs create name=dst provider=github >/dev/null
hf_cmd secrets set --key secrets://github/_default/token --value tok >/dev/null
hf_cmd repos add --org src --name alpha --remotes '[{"url":"https://github.com/src/alpha.git"}]' | hf_assert_event '.type == "repo_added"' 
hf_cmd repos add --org src --name beta --remotes '[{"url":"https://github.com/src/beta.git"}]' | hf_assert_event '.type == "repo_added"' 

# No org to go to, and nothing named: refused before GitHub is asked.
hf_cmd repos fork --org src --to nowhere --names alpha | hf_assert_event '.type == "error" and .code == "not_found"'
hf_cmd repos fork --org src --to dst | hf_assert_event '.type == "error" and .code == "validation"'

# A plan: alpha would be forked, beta is one already, gamma is held for something else, delta is not there. Nothing is posted.
out=$(hf_cmd repos fork --org src --to dst --include '*' --names gamma,delta)
echo "$out" | hf_assert_event '.type == "forked" and .name == "alpha" and .state == "planned" and .private == true and .registered == false'
echo "$out" | hf_assert_event '.type == "forked" and .name == "beta" and .state == "exists" and .url == "https://x/dst/beta"'
echo "$out" | hf_assert_event '.type == "forked" and .name == "gamma" and .state == "failed" and (.message | test("not a fork of src/gamma"))'
echo "$out" | hf_assert_event '.type == "forked" and .name == "delta" and .state == "failed"'
echo "$out" | hf_assert_event '.type == "fork_summary" and .planned == 1 and .exists == 1 and .failed == 2 and .dry_run == true'
[[ "$(curl -s "http://127.0.0.1:$PORT/posts")" == "[]" ]] || { echo "a plan posted to the forge" >&2; exit 1; }
! grep -q 'dst/alpha.git' "$HF_CONFIG/orgs/dst.yaml" || { echo "a plan added alpha to dst" >&2; exit 1; }

# For real: alpha is forked, and alpha and beta are the destination's repos here.
out=$(hf_cmd repos fork --org src --to dst --names alpha,beta --execute true)
echo "$out" | hf_assert_event '.type == "forked" and .name == "alpha" and .state == "forked" and .url == "https://x/dst/alpha" and .registered == true'
echo "$out" | hf_assert_event '.type == "forked" and .name == "beta" and .state == "exists" and .registered == true'
echo "$out" | hf_assert_event '.type == "fork_summary" and .forked == 1 and .exists == 1 and .failed == 0 and .dry_run == false'
curl -s "http://127.0.0.1:$PORT/posts" | grep -q '"organization": "dst"' || { echo "the fork was not asked for the destination" >&2; exit 1; }
grep -q 'https://github.com/dst/alpha.git' "$HF_CONFIG/orgs/dst.yaml" || { echo "alpha is not among dst's repos" >&2; exit 1; }
grep -q 'https://github.com/dst/beta.git' "$HF_CONFIG/orgs/dst.yaml" || { echo "beta is not among dst's repos" >&2; exit 1; }

# Again: both are there, nothing is forked twice or added twice.
out=$(hf_cmd repos fork --org src --to dst --names alpha,beta --execute true)
echo "$out" | hf_assert_event '.type == "fork_summary" and .forked == 0 and .exists == 2'
[[ "$(grep -c 'dst/alpha.git' "$HF_CONFIG/orgs/dst.yaml")" == 1 ]] || { echo "alpha was added twice" >&2; exit 1; }
echo PASS
