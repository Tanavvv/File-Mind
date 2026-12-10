varying vec3 vP; varying vec3 vN; varying vec3 vV;
void main(){
  vP = position; vN = normalMatrix * normal;
  vec4 mv = modelViewMatrix * vec4(position, 1.0);
  vV = -mv.xyz; gl_Position = projectionMatrix * mv;
}
