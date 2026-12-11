"""Diagnostic: brute-force dot/cosine rank of the gold turn using the same embedder
(no memory system). Usage: python diag_cosine.py <conversation_id> [out.json]"""
import json,sys,time,os
sys.path.insert(0,'benchmarks/paraphrase')
from build_cues import conv_turns
import torch; torch.set_num_threads(4)
from sentence_transformers import SentenceTransformer
import numpy as np
cid=sys.argv[1]
doc=json.load(open('benchmarks/paraphrase/cues_v1.json')); data={s['sample_id']:s for s in json.load(open('/workspace/fl-evals/data/locomo10.json'))}
tl=list(conv_turns(data[cid]).items()); m=SentenceTransformer('sentence-transformers/multi-qa-mpnet-base-dot-v1',device='cpu')
E=m.encode([t for _,t in tl],batch_size=32,convert_to_numpy=True)
out=[]
for c in [c for c in doc['cues'] if c['conversation_id']==cid]:
    q=m.encode([c['cue']],convert_to_numpy=True)[0]
    for name,S in (("dot",E@q),("cos",(E@q)/(np.linalg.norm(E,axis=1)*np.linalg.norm(q)))):
        order=[tl[i][0] for i in np.argsort(-S)]
        out.append({"id":c['id'],"score":name,"gold_rank":order.index(c['gold_dia_id'])+1,"n_turns":len(tl)})
print(json.dumps(out))
json.dump(out,open(sys.argv[2],'w')) if len(sys.argv)>2 else None
