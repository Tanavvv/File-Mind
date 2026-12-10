// Shared value-noise helpers (3 octaves) used by the liquid shell's vertex and fragment stages.
float oh(vec3 p){ p = fract(p*0.3183099 + .1); p *= 17.; return fract(p.x*p.y*p.z*(p.x+p.y+p.z)); }
float on(vec3 x){
  vec3 i = floor(x), f = fract(x); f = f*f*(3.-2.*f);
  return mix(mix(mix(oh(i),oh(i+vec3(1,0,0)),f.x), mix(oh(i+vec3(0,1,0)),oh(i+vec3(1,1,0)),f.x), f.y),
             mix(mix(oh(i+vec3(0,0,1)),oh(i+vec3(1,0,1)),f.x), mix(oh(i+vec3(0,1,1)),oh(i+vec3(1,1,1)),f.x), f.y), f.z);
}
float ofbm(vec3 p){ float a=.5, s=0.; for(int i=0;i<3;i++){ s+=a*on(p); p=p*2.03+7.1; a*=.5; } return s/.875; }
