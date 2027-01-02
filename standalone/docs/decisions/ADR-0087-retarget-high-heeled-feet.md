# ADR-0087: Retarget onto feet rigged for high heels

Status: accepted (2027-01-01, 1.12.9)

## Context

After 1.12.8 the owner reported that their model's ankles twisted in every
retargeted clip. Their model wears high-heeled shoes, so they rigged each
foot as ankle -> heel (the foot bone) and heel -> shoe tip (the toe bone).
The toe *joint* is therefore the heel, behind and below the ankle, and the
toe bone is the sole.

Rest alignment turns each mapped target bone so that the direction to its
first mapped child matches the source's. For a foot that is ankle -> toe
joint. On a Mixamo source that is ankle -> ball of the foot, forward and
down. On her rig it is ankle -> heel, backward and down. Laying one on the
other turned her whole foot by a constant 67-96 degrees against the source
foot (measured on her file, all clips). The source toe bend at the ball was
also applied to her sole at the heel, which folded the shoe.

## Decision

A mapped foot whose mapped toe joint lies behind the ankle, and whose toe
tip (the toe's first child, else its tail) lies in front of it, is a
**heeled foot**. Forward here is the rest facing from `toe_cue`.

* Its rest alignment turns ankle -> toe tip onto a direction with:
  * the heading of the source's ankle -> toe joint, flattened to the
    horizontal;
  * the pitch of the target's own shoe. This is the angle below the
    horizontal of ankle -> tip on the heeled foot whose tip is lowest (the
    planted one).

  So at the source's rest pose she stands in her shoes, pointing where the
  source foot points, and every source foot rotation is applied on top.
* Its toe bone is not driven. The sole rides the foot rigidly, because a
  shoe does not bend at the heel.
* The report lists the feet in `RetargetReport::heeled_feet`, and the
  fidelity report shows them as `RETARGET_HEELED_FOOT`.

Flat feet (toe joint in front of the ankle) are unchanged. The rest of the
skeleton is unchanged.

## Consequences

* On the owner's file (`blondie_v3`), her foot stays at a constant
  bone-space offset from the source foot in every clip (drift below 1.5
  degrees, the sampling step). The constant offset fell from 67-96 degrees
  to 14-33 degrees, and what remains is her shoe's pitch. At T-Pose the shoe
  heading matches the source to 1.3 degrees, and the heel stays on the
  ground.
* The motion's toe bend is lost on heeled feet. This is intended: a shoe
  sole has no ball joint.
* A foot rigged ankle -> heel with a separate ball joint further down the
  chain is not detected as heeled. Only the foot's first mapped toe child is
  examined.

Test: `a_high_heeled_foot_keeps_its_shoe_and_follows_the_source_foot` (five
mutation checks: detection off, sole driven, pitch dropped, heading turned,
detection widened to flat feet).
