#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <time.h>

static int attribute_kind[1024];
static int failed_binds, empty_unbinds;
static int64_t fake_millis;
static int test_clock(clockid_t, struct timespec *);
static int observed_binds;
static int test_open(const char *, int, ...);
static ssize_t test_write(int, const void *, size_t);
#define MANAGER_TEST
#define open test_open
#define write test_write
#define clock_gettime test_clock
#define main manager_entry
#include "../usb_manager.c"
#undef main
#undef clock_gettime
#undef open
#undef write

static int test_open(const char *path, int flags, ...) {
    mode_t permissions=0;
    if(flags&O_CREAT){va_list args;va_start(args,flags);permissions=(mode_t)va_arg(args,int);va_end(args);}
    int fd=open(path,flags,permissions);
    assert(fd<1024);
    if(fd>=0)attribute_kind[fd]=(flags&O_WRONLY)?(!strcmp(path,MANAGER_ROOT "/UDC")?1:2):0;
    return fd;
}
static ssize_t test_write(int fd,const void *value,size_t size) {
    if(attribute_kind[fd]==1){
        char current[128];FILE *input=fopen(MANAGER_ROOT "/UDC","r");assert(input);
        size_t n=fread(current,1,sizeof current,input);assert(fclose(input)==0);
        bool empty=n==0||(n==1&&current[0]=='\n');
        bool unbind=size==1&&((const char*)value)[0]=='\n';
        if(!unbind)observed_binds++;
        if(unbind&&empty){empty_unbinds++;errno=ENODEV;return -1;}
        if(!unbind&&failed_binds){if(failed_binds>0)failed_binds--;errno=EIO;return -1;}
    }
    if(attribute_kind[fd]){assert(ftruncate(fd,0)==0);assert(lseek(fd,0,SEEK_SET)==0);}
    return write(fd,value,size);
}
static void file(const char *path,const char *value) {
    FILE *out=fopen(path,"w");assert(out);assert(fputs(value,out)>=0);assert(fclose(out)==0);
}
static void baseline(void) {
    file(MANAGER_ROOT "/UDC","4100000.udc-controller\n");
    file(MANAGER_ROOT "/idVendor","0x1d6b\n");
    file(MANAGER_ROOT "/idProduct","0x0104\n");
    strcpy(saved_udc,"4100000.udc-controller");strcpy(saved_vendor,"0x1d6b");strcpy(saved_product,"0x0104");
    file(MANAGER_ROOT "/bDeviceClass","0xef\n");
    file(MANAGER_ROOT "/bDeviceSubClass","0x02\n");
    file(MANAGER_ROOT "/bDeviceProtocol","0x01\n");
    strcpy(saved_class,"0xef");strcpy(saved_subclass,"0x02");strcpy(saved_protocol,"0x01");
    mode=BASELINE;stopping=0;failed_binds=0;empty_unbinds=0;observed_binds=0;fake_millis=0;
}
static int test_clock(clockid_t id,struct timespec *out) {
    assert(id==CLOCK_MONOTONIC);
    out->tv_sec=fake_millis/1000;out->tv_nsec=(fake_millis%1000)*1000000;
    return 0;
}
static void expect_link(const char *name) {
    char path[512];struct stat info;
    snprintf(path,sizeof path,"%s/configs/c.1/%s",MANAGER_ROOT,name);
    assert(lstat(path,&info)==0&&S_ISLNK(info.st_mode));
}
int main(void) {
    assert(mkdir(MANAGER_ROOT,0700)==0);
    assert(mkdir(MANAGER_ROOT "/configs",0700)==0);
    assert(mkdir(MANAGER_ROOT "/configs/c.1",0700)==0);
    assert(mkdir(MANAGER_ROOT "/functions",0700)==0);
    assert(mkdir(MANAGER_ROOT "/functions/acm.usb0",0700)==0);
    assert(mkdir(MANAGER_ROOT "/functions/ffs.adb",0700)==0);
    assert(mkdir(MANAGER_ROOT "/functions/accessory.gs2",0700)==0);
    const char start[]="change@/devices/virtual/misc/usb_accessory\0ACTION=change\0ACCESSORY=START\0";

    baseline();handle_uevent(start,sizeof start);
    assert(mode==AOA);expect_link("accessory.gs2");expect_link("ffs.adb");
    puts("PASS kernel AOA START switches without any application command");
    int binds=observed_binds;
    fake_millis=600000;maintain();handle_uevent(start,sizeof start);
    assert(mode==AOA&&observed_binds==binds);
    assert(command_result("arm")<0&&command_result("beat")<0&&command_result("activate")<0);
    assert(mode==AOA);
    puts("PASS no heartbeat deadline; duplicate START is idempotent");
    assert(command_result("restore")==0&&mode==BASELINE);
    expect_link("acm.usb0");expect_link("ffs.adb");
    puts("PASS explicit restoration preserves the ADB function");

    baseline();failed_binds=1;handle_uevent(start,sizeof start);
    assert(mode==BASELINE&&empty_unbinds==0);
    puts("PASS failed accessory bind restores an already-unbound UDC");
    baseline();failed_binds=-1;handle_uevent(start,sizeof start);
    assert(mode==RECOVERING);handle_uevent(start,sizeof start);
    failed_binds=0;fake_millis=201;maintain();
    assert(mode==BASELINE&&empty_unbinds==0);
    puts("PASS failed restoration retries the USB transaction");

    baseline();const char truncated[]="ACCESSORY=START";
    handle_uevent(truncated,sizeof truncated-1);assert(mode==BASELINE);
    const char irrelevant[]="ACCESSORY=SENDSTRING\0";
    handle_uevent(irrelevant,sizeof irrelevant);assert(mode==BASELINE);
    handle_uevent(start,sizeof start);assert(mode==AOA);
    assert(command_result("stop")==0&&mode==BASELINE&&stopping);
    puts("PASS malformed/unrelated events do not switch; stop restores baseline");
    return 0;
}
