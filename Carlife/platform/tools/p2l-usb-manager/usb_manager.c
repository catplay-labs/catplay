/* SPDX-License-Identifier: GPL-3.0-only
 * P2L ConfigFS USB mode manager. Adapted from lycarplay tools/usb_guard.c (d258408).
 * No application arm/beat deadline; kernel AOA START selects accessory mode.
 * No mount, adbd lifecycle or Flash operations. Baseline is ACM + ADB.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#ifdef __linux__
#include <linux/netlink.h>
#endif

#ifndef MANAGER_ROOT
#define MANAGER_ROOT "/sys/kernel/config/usb_gadget/p2l"
#endif
#ifndef MANAGER_STATE
#define MANAGER_STATE "/run/p2l/usb-manager"
#endif
#define CONTROL MANAGER_STATE ".sock"
#define PIDFILE MANAGER_STATE ".pid"
#define CONFIG MANAGER_ROOT "/configs/c.1/"
static volatile sig_atomic_t stopping;
static char saved_vendor[32], saved_product[32], saved_udc[128];
static char saved_class[32], saved_subclass[32], saved_protocol[32];
enum usb_mode { BASELINE, AOA, RECOVERING };
static enum usb_mode mode;
static int64_t retry_at;

static void context(const char *operation) { fprintf(stderr,"usb-manager %s: %s\n",operation,strerror(errno)); }
static int64_t millis(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC,&t)<0) { context("clock_gettime"); exit(1); }
    return (int64_t)t.tv_sec*1000+t.tv_nsec/1000000;
}
static int read_text(const char *path,char *out,size_t cap) {
    int fd=open(path,O_RDONLY|O_CLOEXEC); if(fd<0){context(path);return -1;}
    ssize_t n=read(fd,out,cap-1); int error=errno;
    if(close(fd)<0){context("close read attribute");return -1;}
    if(n<0){errno=error;context(path);return -1;}
    out[n]=0;while(n>0&&(out[n-1]=='\n'||out[n-1]=='\r'))out[--n]=0;
    if((size_t)n==cap-1){fprintf(stderr,"usb-manager attribute too long: %s\n",path);return -1;}
    return 0;
}
static int put(const char *path,const char *value) {
    int fd=open(path,O_WRONLY|O_CLOEXEC);if(fd<0){context(path);return -1;}
    size_t size=strlen(value);ssize_t n=write(fd,value,size);int error=errno;
    if(close(fd)<0){context("close written attribute");return -1;}
    if(n<0||(size_t)n!=size){errno=n<0?error:EIO;context(path);return -1;}
    return 0;
}
static int unlink_link(const char *name) {
    char path[512];snprintf(path,sizeof path,"%s%s",CONFIG,name);
    if(unlink(path)<0){if(errno==ENOENT)return 0;context(path);return -1;}return 0;
}
static int link_function(const char *name) {
    char path[512],target[512];snprintf(path,sizeof path,"%s%s",CONFIG,name);
    snprintf(target,sizeof target,"%s/functions/%s",MANAGER_ROOT,name);
    if(symlink(target,path)<0){context(path);return -1;}return 0;
}
static int bind_saved(void) { char value[160];snprintf(value,sizeof value,"%s\n",saved_udc);return put(MANAGER_ROOT "/UDC",value); }
static int configure(bool accessory) {
    char current_udc[128];
    mode=RECOVERING;
    if(read_text(MANAGER_ROOT "/UDC",current_udc,sizeof current_udc)<0)return -1;
    /* A failed bind leaves UDC empty; recovery must rebuild the links. */
    if(current_udc[0]&&put(MANAGER_ROOT "/UDC","\n")<0)return -1;
    if(unlink_link("acm.usb0")<0||unlink_link("accessory.gs2")<0||unlink_link("ffs.adb")<0)return -1;
    if(put(MANAGER_ROOT "/idVendor",accessory?"0x18d1\n":saved_vendor)<0)return -1;
    if(put(MANAGER_ROOT "/idProduct",accessory?"0x2d01\n":saved_product)<0)return -1;
    if(put(MANAGER_ROOT "/bDeviceClass",accessory?"0x00\n":saved_class)<0||
       put(MANAGER_ROOT "/bDeviceSubClass",accessory?"0x00\n":saved_subclass)<0||
       put(MANAGER_ROOT "/bDeviceProtocol",accessory?"0x00\n":saved_protocol)<0)return -1;
    /* Keep adbd's FunctionFS descriptors alive. AOA has accessory interface 0
       and ADB interface 1; the ACM interface returns with the baseline. */
    if(link_function(accessory?"accessory.gs2":"acm.usb0")<0||link_function("ffs.adb")<0)return -1;
    if(bind_saved()<0)return -1;
    mode=accessory?AOA:BASELINE;
    fprintf(stderr,"usb-manager configured %s at %lldms\n",accessory?"18d1:2d01 accessory+adb":"ACM+ADB baseline",(long long)millis());
    return 0;
}
static int restore(void) {
    if(mode!=BASELINE&&configure(false)<0){retry_at=millis()+200;fprintf(stderr,"usb-manager rollback failed; retaining manager and retrying\n");return -1;}
    return 0;
}
static int switch_aoa(void) {
    if(mode==RECOVERING){fprintf(stderr,"usb-manager START deferred while baseline restoration is pending\n");return -1;}
    if(mode==AOA)return 0;
    if(configure(true)<0){fprintf(stderr,"usb-manager AOA transaction failed; rolling back now\n");if(restore()<0)fprintf(stderr,"usb-manager immediate rollback pending\n");return -1;}
    return 0;
}
static void maintain(void) {
    if(mode==RECOVERING&&millis()>=retry_at){
        if(restore()<0)fprintf(stderr,"usb-manager retry rollback pending\n");
    }
}
static int command_result(const char *command) {
    maintain();
    if(!strcmp(command,"restore"))return restore();
    if(!strcmp(command,"stop")){int result=restore();if(!result)stopping=1;return result;}
    if(!strcmp(command,"status"))return 0;
    fprintf(stderr,"usb-manager unknown command: %s\n",command);return -1;
}
static void accessory_start(void) {
    maintain();
    if(switch_aoa()<0)fprintf(stderr,"usb-manager ACCESSORY=START switch failed\n");
}
static void handle_uevent(const char *bytes,size_t size) {
    for(size_t i=0;i<size;){
        size_t length=strnlen(bytes+i,size-i);
        if(length==size-i){fprintf(stderr,"usb-manager truncated uevent field\n");return;}
        if(!strcmp(bytes+i,"ACCESSORY=START")){
            fprintf(stderr,"usb-manager ACCESSORY=START received\n");
            accessory_start();return;
        }
        i+=length+1;
    }
}
static void on_signal(int sig) { stopping=sig; }
static int unix_socket(const char *path) {
    int fd=socket(AF_UNIX,SOCK_DGRAM,0);if(fd<0){context("control socket");return -1;}
    struct sockaddr_un addr={0};addr.sun_family=AF_UNIX;
    if(strlen(path)>=sizeof addr.sun_path){fprintf(stderr,"usb-manager control path too long\n");close(fd);return -1;}
    strcpy(addr.sun_path,path);
    if(bind(fd,(struct sockaddr*)&addr,sizeof addr)<0){context("bind control socket");close(fd);return -1;}
    if(chmod(path,0600)<0){context("control socket permissions");close(fd);return -1;}
    return fd;
}
static int run_manager(void) {
    int lock=open(PIDFILE,O_RDWR|O_CREAT|O_CLOEXEC,0600);if(lock<0){context("open manager pidfile");return 1;}
    if(flock(lock,LOCK_EX|LOCK_NB)<0){context("manager already running");close(lock);return 1;}
    if(read_text(MANAGER_ROOT "/idVendor",saved_vendor,sizeof saved_vendor)<0||read_text(MANAGER_ROOT "/idProduct",saved_product,sizeof saved_product)<0||read_text(MANAGER_ROOT "/UDC",saved_udc,sizeof saved_udc)<0)return 1;
    if(read_text(MANAGER_ROOT "/bDeviceClass",saved_class,sizeof saved_class)<0||
       read_text(MANAGER_ROOT "/bDeviceSubClass",saved_subclass,sizeof saved_subclass)<0||
       read_text(MANAGER_ROOT "/bDeviceProtocol",saved_protocol,sizeof saved_protocol)<0)return 1;
    if(strcmp(saved_vendor,"0x1d6b")||strcmp(saved_product,"0x0104")){
        fprintf(stderr,"usb-manager requires P2L 1d6b:0104 baseline before starting\n");return 1;
    }
    if(!saved_udc[0]){
        const char *expected=getenv("P2L_UDC");
        if(!expected||!expected[0]||strlen(expected)>=sizeof saved_udc){
            fprintf(stderr,"usb-manager unbound startup needs P2L_UDC from boot controller discovery\n");return 1;
        }
        strcpy(saved_udc,expected);
    }
    if(unlink(CONTROL)<0&&errno!=ENOENT){context("remove stale control socket");return 1;}
    int control=unix_socket(CONTROL);if(control<0)return 1;
    if(ftruncate(lock,0)<0||dprintf(lock,"%ld\n",(long)getpid())<0){context("write manager pidfile");return 1;}
    int events=-1;
#if defined(__linux__) && !defined(MANAGER_TEST)
    if(put("/proc/self/oom_score_adj","-1000\n")<0)return 1;
    events=socket(AF_NETLINK,SOCK_DGRAM,NETLINK_KOBJECT_UEVENT);
    if(events<0){context("uevent socket");return 1;}
    struct sockaddr_nl address={0};address.nl_family=AF_NETLINK;address.nl_pid=getpid();address.nl_groups=1;
    if(bind(events,(struct sockaddr*)&address,sizeof address)<0){context("uevent bind");return 1;}
#endif
    sigset_t empty;sigemptyset(&empty);
    if(sigprocmask(SIG_SETMASK,&empty,NULL)<0){context("unblock manager signals");return 1;}
    signal(SIGHUP,SIG_IGN);signal(SIGTERM,on_signal);signal(SIGINT,on_signal);
    if(configure(false)<0){
        fprintf(stderr,"usb-manager initial baseline bind failed; attempting restoration\n");
        if(restore()<0)fprintf(stderr,"usb-manager initial restoration pending\n");
    }
    fprintf(stderr,"usb-manager READY pid=%ld baseline=%s:%s udc=%s\n",(long)getpid(),saved_vendor,saved_product,saved_udc);
    for(;;){
        maintain();
        if(stopping){if(restore()==0)break;}
        struct pollfd fds[2]={{.fd=control,.events=POLLIN},{.fd=events,.events=POLLIN}};
        int count=poll(fds,events<0?1:2,100);
        if(count<0){if(errno==EINTR){fprintf(stderr,"usb-manager poll interrupted signal=%d\n",(int)stopping);continue;}context("manager poll");stopping=1;continue;}
        maintain();
        if(fds[0].revents&POLLIN){
            char command[64],reply[256];struct sockaddr_un peer;socklen_t size=sizeof peer;
            ssize_t n=recvfrom(control,command,sizeof command-1,0,(struct sockaddr*)&peer,&size);
            if(n<0){context("read manager command");continue;}command[n]=0;int result=command_result(command);
            snprintf(reply,sizeof reply,"{\"ok\":%s,\"pid\":%ld,\"aoa\":%s,\"recovering\":%s}\n",result?"false":"true",(long)getpid(),mode==AOA?"true":"false",mode==RECOVERING?"true":"false");
            if(sendto(control,reply,strlen(reply),0,(struct sockaddr*)&peer,size)<0)context("reply manager command");
        }
        if(events>=0&&(fds[1].revents&POLLIN)){
            char bytes[4096];ssize_t n=recv(events,bytes,sizeof bytes,0);
            if(n<0){context("receive uevent");continue;}
            handle_uevent(bytes,(size_t)n);
        }
    }
    int result=0;
    if(unlink(CONTROL)<0){context("remove stopped control socket");result=1;}
    if(close(control)<0){context("close control socket");result=1;}
    if(events>=0&&close(events)<0){context("close uevent socket");result=1;}
    if(close(lock)<0){context("close manager lock");result=1;}
    return result;
}
static int client(const char *command) {
    char path[108];snprintf(path,sizeof path,"/tmp/p2l-usb-client.%ld",(long)getpid());
    int fd=unix_socket(path);if(fd<0)return 1;
    struct sockaddr_un server={0};server.sun_family=AF_UNIX;strcpy(server.sun_path,CONTROL);
    int result=1;
    if(sendto(fd,command,strlen(command),0,(struct sockaddr*)&server,sizeof server)<0)context("send manager command");
    else {struct pollfd event={.fd=fd,.events=POLLIN};int ready=poll(&event,1,3000);
        if(ready<=0){if(!ready)fprintf(stderr,"usb-manager command reply timeout\n");else context("poll manager reply");}
        else{char bytes[256];ssize_t n=recv(fd,bytes,sizeof bytes-1,0);if(n<0)context("receive manager reply");else{bytes[n]=0;fputs(bytes,stdout);result=strstr(bytes,"\"ok\":true")?0:1;}}}
    if(close(fd)<0){context("close client socket");result=1;}
    if(unlink(path)<0){context("remove client socket");result=1;}return result;
}
int main(int argc,char **argv) {
    umask(0077);
    if(argc!=2){fprintf(stderr,"usage: usb-manager --run|status|restore|stop\n");return 2;}
    if(!strcmp(argv[1],"--run"))return run_manager();
    return client(argv[1]);
}
