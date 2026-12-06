import os,shlex
from pathlib import Path
import boto3
from botocore.config import Config
os.umask(0o077)
client=boto3.Session(profile_name="moonbase-ops",region_name="us-west-2").client("s3",config=Config(signature_version="s3v4"))
bucket='clean-vm-proof-src-462991287121'
key='inputs/prismattyc-plugins/8df1b53451e918dde39308dab49f73904bbba541/owner-a07bb673ff2345a08168b06d9adbba97.tgz'
sha='78e4b514b8682caffab53821e0dfd8a1ad1762dc'
digest='d8524fd91a95b23eaf8de5f5fc13d466d5f4411b5f89b8662556482360c05c8e'
for platform in ("linux","windows"):
 url=client.generate_presigned_url("get_object",Params={"Bucket":bucket,"Key":key},ExpiresIn=3600)
 values={"PROOF_EXPECTED_SHA":sha,"PROOF_CORE_VERSION":"0.3.54","PROOF_BUNDLE_URL":url,"PROOF_BUNDLE_SHA256":digest}
 if platform=="linux":
  prefix="export "+" ".join(k+"="+shlex.quote(v) for k,v in values.items())+"\n"
  name="pt98-linux";extension="sh"
 else:
  prefix="".join("$env:"+k+"='"+v.replace("'","''")+"'\n" for k,v in values.items())
  name="pt98-windows";extension="ps1"
 source=Path(name+".template."+extension)
 target=Path(name+".full."+extension)
 target.write_text(prefix+source.read_text())
 target.chmod(0o600)
 print("Wrote",target,"without printing presigned URLs")
