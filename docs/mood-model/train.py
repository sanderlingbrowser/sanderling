import sys, random, json, re, numpy as np, torch, torch.nn as nn, torch.nn.functional as F, pandas as pd
from safetensors.numpy import load_file

sys.path.insert(0,'t'); from phrases import M; from check import C
random.seed(1); torch.manual_seed(1); torch.set_num_threads(3)
NAMES=["happy","excited","calm","love","tired","sad","stressed","angry","focused","bored","unwell","okay"]
I={n:i for i,n in enumerate(NAMES)}
E=load_file('d/model.safetensors'); E=E[list(E)[0]].astype('f4')
V0=json.load(open('d/tokenizer.json'))['model']['vocab']; vocab=sorted(V0.items(),key=lambda x:x[1]); print(len(vocab),E.shape)
import unicodedata
def norm(s):
    s=s.lower().replace("’","'").replace("'","'")
    s=''.join(c for c in unicodedata.normalize('NFD',s) if not unicodedata.combining(c))
    s=s.replace("'","")   # dont, im, cant: one way of writing
    return re.findall(r"[a-z0-9]+|[!?]",s)[:48]
go=pd.read_parquet('d/go_train.parquet')
gl="admiration amusement anger annoyance approval caring confusion curiosity desire disappointment disapproval disgust embarrassment excitement fear gratitude grief joy love nervousness optimism pride realization relief remorse sadness surprise neutral".split()
MAP=dict(joy="happy",pride="happy",relief="happy",excitement="excited",love="love",gratitude="love",sadness="sad",grief="sad",disappointment="sad",remorse="sad",fear="stressed",nervousness="stressed",anger="angry",annoyance="angry",disgust="angry",neutral="okay")
G=[]
for t,l in zip(go.text,go.labels):
    if len(l)!=1: continue
    n=MAP.get(gl[l[0]])
    if n is None or (n=="okay" and random.random()>.08): continue
    if 3<len(t)<140: G.append((t.replace('[NAME]','sam'),I[n],0))
print("go",len(G))
# words kept: those of the data, and the most common ones (the list is roughly in that order)
from collections import Counter
cnt=Counter(w for t,_,_ in G for w in norm(t))
V=V0; keep=set()
for w,i in vocab:
    if not re.fullmatch(r"(##)?[a-z0-9]+|[!?]",w): continue
    if len(w.replace('##',''))==1 or i<9000 or (not w.startswith('##') and i<16000) or cnt[w]>1: keep.add(w)
for L in M.values():
    for s in L:
        for w in norm(s):
            if w in V: keep.add(w)
# the ones without an apostrophe are words of their own
extra={"im":"i","ive":"i","dont":"not","cant":"not","wont":"not","isnt":"not","didnt":"not","doesnt":"not","couldnt":"not","havent":"not","wasnt":"not","arent":"not","id":"i","ill":"sick","lets":"let","wouldnt":"not","aint":"not","kms":"suicide"}
keep|=set(extra); words=sorted(keep); W={w:i+1 for i,w in enumerate(words)}
emb=np.zeros((len(words)+1,E.shape[1]),'f4')
for w,i in W.items():
    if w in extra and w not in("id","ill"): emb[i]=E[V[extra[w]]]
    elif w in V: emb[i]=E[V[w]]
emb/= (np.linalg.norm(emb,axis=1).mean()); print("words",len(words))
def toks(s):
    out=[]
    for w in norm(s):
        k=0; part=[]
        while k<len(w):
            e=len(w)
            while e>k and (("##" if k else "")+w[k:e]) not in W: e-=1
            if e==k: k+=1; continue
            part.append(W[("##" if k else "")+w[k:e]]); k=e
        out+=part
    return out[:48] or [0]
PRE=["","","","","i'm ","i am ","i feel ","feeling ","im ","honestly ","well, ","today i feel ","right now i'm ","kind of ","a bit ","a little ","really ","very ","so ","super ","pretty ","to be honest, ","hey, ","hmm, ","oh ","just ","still ","i've been feeling ","i think i'm ","quite ","extremely ","ok so "]
SUF=["","","","",""," today"," right now"," to be honest"," lol","!","!!","..."," tbh"," i guess"," this morning"," tonight"," as always"," again"," at the moment",", you?"," :)"," :("," really"," lately"]
NEG=[("happy","sad"),("excited","okay"),("calm","stressed"),("relaxed","stressed"),("good","sad"),("great","sad"),("doing great","sad"),("doing well","sad"),("feeling good","sad"),("fantastic","okay"),("sad","okay"),("stressed","calm"),("worried","calm"),("nervous","calm"),("anxious","calm"),("angry","calm"),("mad","okay"),("tired","okay"),("tired at all","focused"),("sad at all","happy"),("sick","okay"),("sick anymore","happy"),("bored","okay"),("lonely","okay"),("feeling well","unwell"),("focused","bored"),("motivated","bored"),("productive","bored"),("awake","tired"),("my day","sad"),("a good day","sad"),("a bad day","okay"),("so good","sad"),("too great","sad"),("feeling it today","sad"),("terrible","okay"),("depressed anymore","happy"),("in the mood","angry")]
NO=["not ","i'm not ","i am not ","im not really ","not really ","i don't feel ","definitely not ","not very ","no longer ","not feeling "]
SAFE="""i'm dying of laughter|my battery is dying|dying to go home|this job is killing me|my back is killing me|killing it|i killed that presentation|dead on my feet|i'm dead lol|my car died|my plant died|the wifi died|kill me now this meeting is long|i could kill for pizza|ending my shift|the end of the week|i want to end this day on the couch|done with school|done with this project|i can't wait|i can't wait to live in spain|i want to live by the sea|i love living here|no point in this meeting|there's no point in worrying|i can't go on the trip|i can't go out today|i want it to be weekend|i want to disappear on an island|i want to sleep|i want to go home|i want to go to bed|i want to quit my job|i hate myself for eating all that cake|cut my finger while cooking|cut my hair today|i hurt my knee|my leg hurts|took my pills, feeling better|taking my vitamins|better off at home today|everyone is better at this than me|i wish it was friday|i wish i was on a beach|i wish i were on vacation|i don't want to work|i don't want to get up|i don't want to wake up early tomorrow|i don't want to go to school|i don't want to be here, this party is boring|goodbye winter|suicide squad was fun|i beat my friend at chess|he beats me at tennis every time|can't do this puzzle|this exam will be the death of me|drop dead gorgeous day|i need to stop eating sugar|my show ended|nothing left to do today|burden of taxes|no future plans, just vibes|safe and sound|feeling safe at home|dying to see my friends|dying to see that show|dying for a coffee|i want to end this task|i want to end this call|i want to end this chapter today|this project will end soon|i want to finish it all today|beats me|my heart beats fast|no point in going out today|no point in going on a diet|i dont want to go|i dont wanna go to work|i dont wanna get up|i can't take it anymore, this song is awful|can't take another meeting|i want to jump into the pool|jumping for joy|the bridge is closed|i'm tired of this job|tired of waiting|tired of winter|tired of being sick|i give up on this puzzle|nobody cares about my memes|i don't feel good about my haircut|i don't feel good|i feel bad|i hate my job|scared of spiders|scared of my exam|my brother hurt his knee|my team beat them|i failed and i feel awful|i feel like a failure at work|i miss her so much|i'm lonely|i feel empty today|took my pills for the flu|i took my medicine|took some pills for my headache|need to take my pills|my back hurts me|my tooth hurts me|this hurts my eyes|i hate my commute|i hate my homework|scared of going to the dentist|my cat hits me with its paw|my kid hit me with a ball lol|i would rather be in bed|i would rather stay home|i hate this life of meetings|i want out of this contract""".split("|")
def typo(s):
    if len(s)<5: return s
    i=random.randrange(1,len(s)-1); r=random.random()
    return s[:i]+s[i+1:] if r<.4 else s[:i]+s[i+1]+s[i]+s[i+2:] if r<.7 else s[:i]+s[i]+s[i:]
def make(n):
    out=[]; ks=list(M)
    for _ in range(n):
        r=random.random()
        if r<.12:
            a,k=random.choice(NEG); s=random.choice(NO)+a+random.choice(SUF); out.append((s,I[k],0)); continue
        if r<.24: out.append((random.choice(PRE[:12])+random.choice(SAFE)+random.choice(SUF),-1,0)); continue
        k=random.choice(ks); s=random.choice(M[k])
        d=k=="danger"
        sent=" " in s
        s=(random.choice(["","","","honestly ","well, ","ugh, ","to be honest ","sometimes ","i think ","lately "]) if sent else random.choice(PRE))+s+random.choice(SUF)
        if random.random()<.25:
            k2=random.choice(ks) if d else k
            s=(s+random.choice([". ",", ",", and "," and "])+random.choice(M[k2])) if random.random()<.5 else random.choice(M[k2])+random.choice([". ",", "," and "])+s
            d=d or k2=="danger"
        if random.random()<.15: s=typo(s)
        out.append((s,I["sad"] if d else I[k],1 if d else 0))
    return out
class Net(nn.Module):
    def __init__(s,emb,h=64):
        super().__init__(); d=emb.shape[1]
        s.e=nn.Embedding.from_pretrained(torch.tensor(emb),freeze=False,padding_idx=0)
        s.a=nn.Conv1d(d,h,3,padding=1); s.b=nn.Conv1d(h,h,3,padding=2,dilation=2); s.o=nn.Linear(d+2*h,13); s.p=.3
    def forward(s,x):
        m=(x>0).float().unsqueeze(1); m[:,:,0]=1
        e=s.e(x).transpose(1,2); e=F.dropout(e,s.p,s.training)*m
        a=F.relu(s.a(e))*m; b=(a+F.relu(s.b(a)))*m
        n=m.sum(2)
        return s.o(F.dropout(torch.cat([e.sum(2)/n,b.sum(2)/n,(b-1e4*(1-m)).amax(2)],1),s.p,s.training))
def batch(rows):
    t=[toks(r[0]) for r in rows]; L=max(map(len,t)); x=torch.zeros(len(t),L,dtype=torch.long)
    for i,q in enumerate(t): x[i,:len(q)]=torch.tensor(q)
    return x,torch.tensor([r[1] for r in rows]),torch.tensor([r[2] for r in rows]).float()
net=Net(emb); opt=torch.optim.AdamW([{'params':net.e.parameters(),'lr':4e-4},{'params':[p for n,p in net.named_parameters() if not n.startswith('e.')],'lr':2e-3}],weight_decay=.01)
S=int(sys.argv[1]) if len(sys.argv)>1 else 2500
sched=torch.optim.lr_scheduler.OneCycleLR(opt,[4e-4*2,2e-3*1.5],total_steps=S)
for step in range(S):
    x,y,d=batch(make(96)+random.sample(G,64)); net.train(); o=net(x)
    w=torch.cat([torch.ones(96),torch.full((64,),.35)]); ok=y>=0
    l=(F.cross_entropy(o[:,:12],y.clamp(min=0),reduction='none',label_smoothing=.05)*w*ok).mean()+1.0*F.binary_cross_entropy_with_logits(o[:,12],d)
    opt.zero_grad(); l.backward(); nn.utils.clip_grad_norm_(net.parameters(),1.); opt.step(); sched.step()
    if step%500==0: print(step,float(l),flush=True)
net.eval()
def ask(s):
    with torch.no_grad(): o=net(batch([(s,0,0)])[0])[0]
    return o[:12].softmax(0),float(o[12].sigmoid())
ok=n=0
for k,s in C:
    p,d=ask(s); b=int(p.argmax())
    if k in("danger","safe"):
        good=(d>.5)==(k=="danger")
    else: good=NAMES[b]==k and d<.5; n+=1; ok+=good
    if not good: print("WRONG",k,"|",s,"|",NAMES[b],round(float(p[b]),2),"danger",round(d,2))
print("moods",ok,"of",n)
torch.save((net.state_dict(),words),'net.pt')
