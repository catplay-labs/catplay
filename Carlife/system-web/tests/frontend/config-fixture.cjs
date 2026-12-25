'use strict';
module.exports = {
  persist_dir:'/persist/p2l', oem_bt_mac:'', telephony_mode:'duplex_ch4_ch5', siri_reply_channel:'ch4',
  hangup_recovery:{mode:'borrow', delay_ms:1000},
  mic_after_tips_ms:0, ch4_sample_rate:16000, carlife_transport:'usb', carlife_tcp_bind:'0.0.0.0',
  playback:{
    media_start_ms:0, nav_start_ms:0, speech_start_ms:0, telephony_start_ms:0,
    voice_buffer_ms:80, mic_buffer_ms:160, max_video_fps:30
  },
  audio_latencies_ms:Object.fromEntries(['media','telephony','speech_recognition','alert','nav'].map(role=>[role,{input:0,output:0}]))
};
