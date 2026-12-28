#!/bin/bash
# 初始化并在前台启动达梦。比镜像自带的脚本快，还能设置加密：
# ENCRYPT 是 ENABLE_ENCRYPT（0 不加密，1 SSL 加密和认证，3 国密 SSL，4 只加密），CIPHER 是 COMM_ENCRYPT_NAME。
set -e
export LANG=en_US.UTF-8
bin=/opt/dmdbms/bin
data=/opt/dmdbms/data
ini=$data/DAMENG/dm.ini
cd $bin
if [ ! -f $ini ]; then
  ./dminit PATH=$data PAGE_SIZE=8 EXTENT_SIZE=16 LOG_SIZE=256 INSTANCE_NAME="$INSTANCE_NAME" \
    UNICODE_FLAG="$UNICODE_FLAG" CASE_SENSITIVE="$CASE_SENSITIVE" \
    SYSDBA_PWD="$SYSDBA_PWD" SYSAUDITOR_PWD="$SYSDBA_PWD"
  sed -i "s/^\(\s*COMM_ENCRYPT_NAME\s*=\)[^#]*/\1 ${CIPHER:-} /; s/^\(\s*ENABLE_ENCRYPT\s*=\)[^#]*/\1 ${ENCRYPT:-0} /" $ini
fi
args=()
if [ "${ENCRYPT:-0}" = 3 ]; then
  # 证书文件里只放签名证书和加密证书，带上根证书时服务器不能启动。
  mkdir -p server_gmssl
  cp /gm/server.pem server_gmssl/double_certs.pem
  cp /gm/root.pem server_gmssl/rootcacert.pem
  cp /gm/sign-key.pem server_gmssl/signkey.pem
  cp /gm/enc-key.pem server_gmssl/enckey.pem
  args=(signkey_pass=1234 enckey_pass=1234)
fi
# 健康检查在这个文件里找 SYSTEM IS READY。
exec ./dmserver path=$ini -noconsole "${args[@]}" > >(tee /tmp/dm.log)
