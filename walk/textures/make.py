import torch, sys, time, json
from diffusers import UNet2DConditionModel, AutoencoderKL, EulerDiscreteScheduler, StableDiffusionXLPipeline, StableDiffusionXLImg2ImgPipeline
from PIL import Image
from transformers import CLIPTextModel, CLIPTextModelWithProjection, CLIPTokenizer
from safetensors.torch import load_file
torch.set_num_threads(4); D=torch.bfloat16; M='./m/'
with torch.device('meta'): u=UNet2DConditionModel.from_config(UNet2DConditionModel.load_config(M+'unet'))
u.load_state_dict({k:v.to(D) for k,v in load_file(M+'unet/light.safetensors').items()},assign=True)
pipe=StableDiffusionXLPipeline(vae=AutoencoderKL.from_pretrained(M+'vae',torch_dtype=D),text_encoder=CLIPTextModel.from_pretrained(M+'te1',torch_dtype=D),
 text_encoder_2=CLIPTextModelWithProjection.from_pretrained(M+'te2',torch_dtype=D),tokenizer=CLIPTokenizer.from_pretrained(M+'tok1'),tokenizer_2=CLIPTokenizer.from_pretrained(M+'tok2'),
 unet=u,scheduler=EulerDiscreteScheduler.from_pretrained(M+'sched',timestep_spacing='trailing'),add_watermarker=False)
# Around the edges, so that the picture repeats without a seam.
for part in (pipe.unet,pipe.vae):
    for m in part.modules():
        if isinstance(m,torch.nn.Conv2d) and m.padding!=(0,0): m.padding_mode='circular'; m._reversed_padding_repeated_twice=[m.padding[1]]*2+[m.padding[0]]*2
pipe.unet.to(memory_format=torch.channels_last)
two=StableDiffusionXLImg2ImgPipeline(**pipe.components,add_watermarker=False)
jobs=json.load(open(sys.argv[1])); only=sys.argv[2:]
for name,(prompt,seeds,size,*strength) in jobs.items():
    if only and name not in only: continue
    for s in seeds:
        t=time.time()
        g=dict(prompt=prompt,num_inference_steps=8,guidance_scale=0,generator=torch.Generator().manual_seed(s))
        im=two(image=Image.open(f'./guide-{name}.png'),strength=strength[0],**g).images[0] if strength else pipe(prompt,num_inference_steps=8,guidance_scale=0,width=size,height=size,generator=torch.Generator().manual_seed(s)).images[0]
        im.save(f'./out/{name}-{s}.png'); print(name,s,round(time.time()-t),flush=True)
