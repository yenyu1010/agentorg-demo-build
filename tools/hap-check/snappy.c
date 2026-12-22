/* stage_preview.html 內嵌的 Snappy 解壓程式。重新編譯：
   clang --target=wasm32 -O3 -msimd128 -nostdlib -Wl,--no-entry -Wl,--import-memory -Wl,--strip-all -o snappy.wasm snappy.c
   再把 base64 結果貼到 stage_preview.html 的 WASM 常數 */
typedef unsigned char u8;typedef unsigned int u32;typedef unsigned long long u64;typedef unsigned long uz;
typedef int v16 __attribute__((vector_size(16),aligned(1)));
#define L(p) (*(u32 __attribute__((aligned(1)))*)(p))
/* 回傳解壓長度，0 表示資料錯誤。src/dst 之後都需預留 64 bytes */
__attribute__((export_name("d"))) u32 d(const u8*s,u32 n,u8*o0,u32 cap){
 const u8*e=s+n;u32 len=0,sh=0;u8 b;do{if(s>=e||sh>28)return 0;b=*s++;len|=(u32)(b&127)<<sh;sh+=7;}while(b&128);
 if(!len||len>cap)return 0;u8*o=o0,*oe=o0+len;
 while(s<e){u32 t=*s++,l,off;
  if(!(t&3)){l=t>>2;if(l>59){u32 k=l-59;if((u32)(e-s)<k)return 0;l=L(s)&(0xffffffffu>>(32-8*k));s+=k;}
   if(l>=(u32)(e-s)||l>=(u32)(oe-o))return 0;l++;u32 i=0;do{*(v16*)(o+i)=*(v16*)(s+i);i+=16;}while(i<l);s+=l;o+=l;continue;}
  if((t&3)==1){if(s>=e)return 0;l=((t>>2)&7)+4;off=((t>>5)<<8)|*s++;}
  else if((t&3)==2){if(e-s<2)return 0;l=(t>>2)+1;off=s[0]|s[1]<<8;s+=2;}
  else{if(e-s<4)return 0;l=(t>>2)+1;off=L(s);s+=4;}
  if(!off||off>(u32)(o-o0)||l>(u32)(oe-o))return 0;
  const u8*c=o-off;u32 i=0;
  if(off>=16)do{*(v16*)(o+i)=*(v16*)(c+i);i+=16;}while(i<l);
  else if(off>=8)do{*(u64 __attribute__((aligned(1)))*)(o+i)=*(u64 __attribute__((aligned(1)))*)(c+i);i+=8;}while(i<l);
  else for(;i<l;i++)o[i]=c[i];
  o+=l;}
 return o==oe?len:0;}
